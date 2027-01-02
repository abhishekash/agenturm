//! Rust application composition boundary.
//!
//! The app exposes generic kernel extension registration, durable refresh,
//! explicit one-shot and configured multi-source usage collection, and a
//! full-screen durable-history viewer and Linux/macOS user service management.

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod adapter_install;
mod attention;
#[cfg(target_os = "linux")]
mod attention_native;
mod backfill;
#[cfg(target_os = "linux")]
pub use attention_native::NativeOptions as NativeAttentionOptions;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod broker_cli;
pub mod capability_report;
pub mod capture_diagnostics;
mod cockpit_host;
mod cockpit_startup;
mod cockpit_workflows;
mod content_preview;
mod decision_dispatch;
mod decision_health;
mod decision_loader;
mod decision_page;
mod decision_visits;
mod discovery;
mod doctor;
mod eval_detail_cli;
mod eval_import;
mod evidence_inbox_page;
mod findings;
mod handoff_export;
mod history_change_watch;
mod host_cli;
mod inspector_activity;
mod investigate_cli;
mod local_collector;
mod local_collector_watch;
mod local_day;
mod mcp_inventory;
mod metric_history;
mod native_session_context;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod new_window;
mod permission_history;
mod private_output;
mod prompt_history;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod remote_history;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod remote_review;
mod retention_cli;
mod review_receipt;
mod roster_refresh;
mod session_display;
mod session_evidence;
mod session_projects;
mod session_titles;
mod span_jsonl_follow;
mod span_jsonl_import;
mod storage_cli;
mod storage_workflows;
mod summary_cli;
mod task_cli;
mod task_git;
mod telemetry_payload_cli;
mod trace_import;
mod trace_progress;
mod trace_receiver;
mod trace_run;
mod tracing_setup;
mod usage_history;
mod view_export;
mod workflow_alerts;
mod workflow_route;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use broker_cli::{BrokerExecutionError, execute as execute_broker};

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use adapter_install::execute as execute_adapter_install;

pub use attention::{AttentionOptions, execute_attention};
pub use content_preview::{ContentOptions, execute_content, execute_content_stdout};
pub use discovery::{discover, execute_discover};
pub use doctor::{DoctorOptions, DoctorReport, execute_doctor};
pub use eval_detail_cli::{EvalDetailOptions, execute_eval_detail_stdout};
pub use eval_import::{EvalOptions, execute_evals};
pub use host_cli::{HostOptions, execute as execute_host};
pub use investigate_cli::{InvestigationOptions, execute_investigation};
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use new_window::{WindowOptions, execute as execute_new_window};
pub use private_output::with_private_stdout;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use remote_history::{RemoteHistoryOptions, execute_remote_cockpit};
#[cfg(target_os = "linux")]
pub use remote_review::{LegacyReviewOptions, execute_legacy_review};
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use remote_review::{RemoteReviewOptions, execute_remote_review};
pub use retention_cli::{RetentionOptions, execute_retention};
pub use review_receipt::ReviewOutput;
pub use span_jsonl_follow::{SpanJsonlFollowOptions, execute_span_jsonl_follow};
pub use span_jsonl_import::{SpanJsonlImportOptions, execute_span_jsonl_import};
pub use storage_cli::{StorageCommandOutput, StorageOptions, execute_storage};
pub use summary_cli::{SummaryOptions, execute_summary};
pub use task_cli::{TaskOptions, execute_task, execute_task_stdout};
pub use telemetry_payload_cli::{PayloadCommand, execute_payload_stdout};
pub use trace_import::{TraceImportOptions, execute_trace_import};
pub use trace_receiver::{TraceReceiverOptions, execute_trace_receiver};
pub use trace_run::{TraceRunOptions, execute_trace_run};

use agenturm_kernel::ReadSnapshot;
use agenturm_kernel::retained_history::HistoryProjection;
use agenturm_kernel::{
    Capability, ExtensionId, ExtensionPlugin, Harness, Kernel, MAX_DURABLE_SNAPSHOT_OBSERVATIONS,
    MetricRow, Observation, ObservationExtension, ObservationKind, ObservationPosition,
    ObservationQuery, ObservationStore, PaneModel, RegistrationError, Snapshot, SourceAdapter,
    UiContribution,
};
use agenturm_runtime::{
    CODEX_PLUGIN_ID, ExtensionDataGrant, ObservationFormat, ProcessConfig,
    ProcessObservationExtension, ProcessObservationExtensionConfig, ProcessSource,
    verify_extension_artifact,
};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use agenturm_service::ServiceSpec;
#[cfg(target_os = "macos")]
use agenturm_service::{
    Launchctl, current_gui_domain, install_user_launch_agent, start_cockpit_launch_agent,
    status_user_launch_agent, uninstall_user_launch_agent,
};
#[cfg(target_os = "linux")]
use agenturm_service::{
    Systemctl, install_user_service, status_user_service, uninstall_user_service,
};
use agenturm_store::{
    CompactStore, ResolvedTraceReview, ReviewKey, ReviewLedger,
    ReviewVersion as StoredReviewVersion, SessionPosition, SessionQuery, Store, TraceReviewQuery,
};
use agenturm_ui::{
    HistorySelection, McpSearchScope, NativeSessionContext, ProjectOrigin, RecordedSession,
    ReviewVersion, SessionCatalog, SessionCursor, SessionView, WorkerOutcome, WorkspaceRequest,
    WorkspaceResponse, WorkspaceView,
};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const MAX_COLLECTION_CONFIG_BYTES: u64 = 256 * 1024;
const MAX_PLUGIN_CATALOG_BYTES: u64 = 64 * 1024;
const MAX_PROCESS_EXTENSION_CATALOG_ENTRIES: usize = 64;
const MAX_ENABLED_PROCESS_EXTENSIONS: usize = 4;
const MAX_PROCESS_EXTENSION_ARTIFACT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_CONFIGURED_SOURCES: usize = 16;
const FOLLOW_INTERVAL: Duration = Duration::from_secs(5);
const INSPECT_PAGE_SIZE: usize = 500;
const ROSTER_PAGE_SIZE: usize = 200;
const PARTIAL_RUN_STATES: &str =
    "Some run states are unavailable until the history index is upgraded";

#[cfg(target_os = "linux")]
const SERVICE_STATUS_LINE: &str =
    "Managed user service: Linux systemd install/status/uninstall available\n";
#[cfg(target_os = "macos")]
const SERVICE_STATUS_LINE: &str =
    "Managed user service: macOS launchd install/status/uninstall available\n";
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
const SERVICE_STATUS_LINE: &str = "Managed user service: management unavailable\n";

pub struct AgenturmApp {
    kernel: Kernel,
}

impl AgenturmApp {
    pub fn new(kernel: Kernel) -> Self {
        Self { kernel }
    }

    pub fn empty_composition() -> Self {
        Self::new(Kernel::new())
    }

    pub fn default_composition() -> Self {
        let mut app = Self::empty_composition();
        app.register_capability(
            ExtensionId::parse("capability.overview").expect("built-in extension ID is valid"),
            OverviewCapability,
        )
        .expect("built-in capability registers once");
        app.register_ui_contribution(
            ExtensionId::parse("pane.overview").expect("built-in extension ID is valid"),
            OverviewPane,
        )
        .expect("built-in pane registers once");
        app
    }

    pub fn refresh(&mut self) -> Snapshot {
        self.kernel.refresh()
    }

    pub fn refresh_durable(&mut self, store: &mut impl ObservationStore) -> Snapshot {
        self.kernel.refresh_with_store(store)
    }

    pub fn refresh_history_query(
        &mut self,
        store: &impl ObservationStore,
        query: ObservationQuery,
    ) -> Snapshot {
        self.kernel.refresh_query_with_store(store, query)
    }

    pub fn register_harness(
        &mut self,
        id: ExtensionId,
        harness: impl Harness + 'static,
    ) -> Result<(), RegistrationError> {
        self.kernel.register_harness(id, harness)
    }

    pub fn register_source_adapter(
        &mut self,
        id: ExtensionId,
        source: impl SourceAdapter + 'static,
    ) -> Result<(), RegistrationError> {
        self.kernel.register_source_adapter(id, source)
    }

    pub fn register_capability(
        &mut self,
        id: ExtensionId,
        capability: impl Capability + 'static,
    ) -> Result<(), RegistrationError> {
        self.kernel.register_capability(id, capability)
    }

    pub fn register_observation_extension(
        &mut self,
        id: ExtensionId,
        extension: impl ObservationExtension + 'static,
    ) -> Result<(), RegistrationError> {
        self.kernel.register_observation_extension(id, extension)
    }

    pub fn register_ui_contribution(
        &mut self,
        id: ExtensionId,
        contribution: impl UiContribution + 'static,
    ) -> Result<(), RegistrationError> {
        self.kernel.register_ui_contribution(id, contribution)
    }

    /// Installs a build-time extension package atomically. The package's
    /// contribution code remains trusted in-process Rust code.
    pub fn install_plugin(
        &mut self,
        plugin: impl ExtensionPlugin + 'static,
    ) -> Result<(), RegistrationError> {
        self.kernel.register_plugin(plugin)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Command {
    Help,
    Version,
    Status,
    Attention(AttentionOptions),
    Host(HostOptions),
    Task(TaskOptions),
    Inspect(InspectOptions),
    Cockpit {
        db: Option<PathBuf>,
        extensions: ResolvedExtensionCatalog,
    },
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    Window(WindowOptions),
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    RemoteCockpit(RemoteHistoryOptions),
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    RemoteReview(RemoteReviewOptions),
    #[cfg(target_os = "linux")]
    LegacyReview(Box<LegacyReviewOptions>),
    Query(HistoryQueryOptions),
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    Broker(broker_cli::BrokerOptions),
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    InstallAdapter(adapter_install::Options),
    Review {
        query: HistoryQueryOptions,
        selection: ReviewSelection,
        output: ReviewOutput,
    },
    Investigate(InvestigationOptions),
    Backup {
        db: PathBuf,
        output: PathBuf,
    },
    BackupWorkspace {
        db: PathBuf,
        output: PathBuf,
        compact_v4: bool,
    },
    RestoreWorkspace {
        bundle: PathBuf,
        output: PathBuf,
        compact_v4: bool,
    },
    Prune {
        db: PathBuf,
        before_unix_ns: u64,
    },
    Storage(StorageOptions),
    Content(ContentOptions),
    TracePayload(PayloadCommand),
    EvalDetail(EvalDetailOptions),
    Retention(RetentionOptions),
    Summary(SummaryOptions),
    Ingest(IngestOptions),
    ImportTraces(TraceImportOptions),
    ImportJsonl(SpanJsonlImportOptions),
    WatchJsonl(SpanJsonlFollowOptions),
    Evals(EvalOptions),
    ServeTraces(TraceReceiverOptions),
    Run(TraceRunOptions),
    Collect(ConfiguredCollectOptions),
    CaptureDiagnostics(capture_diagnostics::CaptureDiagnosticsOptions),
    Discover {
        sessions_per_harness: usize,
        follow: bool,
    },
    Doctor(DoctorOptions),
    Service(ServiceCommand),
}

/// Read-only inspector options, including explicitly selected process
/// extensions resolved from a user-managed catalog.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InspectOptions {
    pub db: PathBuf,
    pub extensions: ResolvedExtensionCatalog,
}

/// Selected extension entries with canonical executable paths. The runtime
/// owns SHA-256 verification and process startup.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ResolvedExtensionCatalog {
    pub extensions: Vec<ResolvedProcessExtension>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedProcessExtension {
    pub plugin_id: ExtensionId,
    pub executable: PathBuf,
    pub sha256: String,
    pub protocol: u32,
    pub features: BTreeSet<String>,
    pub grants: BTreeSet<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ServiceCommand {
    Install {
        config: PathBuf,
        db: PathBuf,
        interval_ms: u64,
    },
    Uninstall,
    Status,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConfiguredCollectOptions {
    pub config: PathBuf,
    pub db: PathBuf,
    pub watch_interval: Option<Duration>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CollectionReport {
    pub summary: String,
    pub failed_sources: usize,
    pub global_failures: Vec<String>,
    discovery: Option<discovery::DiscoveryCoverage>,
}

impl CollectionReport {
    pub fn has_failures(&self) -> bool {
        self.failed_sources > 0 || !self.global_failures.is_empty()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WatchReport {
    pub cycles: usize,
    pub had_failures: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CollectionConfigFile {
    version: u32,
    #[serde(default)]
    plugin_host: PathBuf,
    #[serde(default)]
    plugin_catalog: Option<PathBuf>,
    #[serde(default)]
    sources: Vec<CollectionSourceInput>,
    #[serde(default)]
    follow: Option<discovery::FollowDiscovery>,
    #[serde(default)]
    host: Option<host_cli::HostCaptureConfig>,
}

#[derive(Debug, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct CollectionSourceInput {
    plugin_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    adapter: Option<PathBuf>,
    source_root: PathBuf,
    source_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AdapterCatalogFile {
    version: u32,
    plugins: Vec<AdapterCatalogEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AdapterCatalogEntry {
    plugin_id: String,
    #[serde(default)]
    display_name: Option<Box<str>>,
    #[serde(default)]
    roster_format: Option<Box<str>>,
    adapter: PathBuf,
    sha256: String,
    protocol: u32,
    features: Vec<String>,
    #[serde(default = "default_observation_format")]
    observation_format: String,
    #[serde(default)]
    discovery: Option<discovery::DiscoveryRegistration>,
}

#[derive(Debug)]
struct ValidatedAdapter {
    adapter: PathBuf,
    display_name: Option<Box<str>>,
    roster_format: Option<Box<str>>,
    sha256: String,
    features: Vec<String>,
    observation_format: ObservationFormat,
    discovery: Option<discovery::DiscoveryRegistration>,
}

fn default_observation_format() -> String {
    ObservationFormat::default().to_string()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProcessExtensionCatalogFile {
    version: u32,
    extensions: Vec<ProcessExtensionCatalogEntry>,
    #[serde(default)]
    enabled: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProcessExtensionCatalogEntry {
    plugin_id: String,
    executable: PathBuf,
    sha256: String,
    protocol: u32,
    features: Vec<String>,
    grants: Vec<String>,
}

#[derive(Clone, Debug)]
struct ConfiguredSource {
    plugin_id: String,
    adapter: PathBuf,
    source_root: PathBuf,
    source_id: String,
    artifact_sha256: Option<String>,
    features: Option<Vec<String>>,
    observation_format: ObservationFormat,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IngestOptions {
    pub plugin_id: String,
    pub plugin_host: PathBuf,
    pub adapter: PathBuf,
    pub source_root: PathBuf,
    pub db: PathBuf,
    pub source_id: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HistoryQueryOptions {
    pub db: PathBuf,
    pub harness_id: Option<String>,
    pub session_id: Option<String>,
    pub before: Option<ObservationPosition>,
    pub snapshot_id: Option<ReadSnapshot>,
    pub limit: usize,
}

impl HistoryQueryOptions {
    fn observation_query(&self) -> ObservationQuery {
        ObservationQuery {
            harness_id: self.harness_id.clone(),
            session_id: self.session_id.clone(),
            before: self.before.clone(),
            snapshot_id: self.snapshot_id,
            limit: self.limit,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewSelection {
    anchor: ReviewAnchor,
    linked_traces: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum ReviewAnchor {
    StandaloneTrace {
        trace_id: String,
        worker_id: Option<String>,
    },
    Turn {
        turn_id: String,
        worker_id: Option<String>,
    },
    Trace {
        trace_id: String,
        trace_source_id: String,
        expected_worker_id: Option<String>,
    },
}

struct OverviewCapability;

impl Capability for OverviewCapability {
    fn evaluate(&self, observations: &[Observation]) -> Result<Vec<MetricRow>, String> {
        let mut usage_events = 0usize;
        let mut reported_total_events = 0usize;
        let mut reported_total_tokens = 0u64;
        for row in observations {
            if let ObservationKind::Usage { total_tokens, .. } = &row.kind {
                usage_events += 1;
                if let Some(total) = total_tokens {
                    reported_total_events += 1;
                    reported_total_tokens = reported_total_tokens
                        .checked_add(*total)
                        .ok_or_else(|| "reported token total exceeds u64".to_owned())?;
                }
            }
        }
        Ok(vec![
            MetricRow {
                label: "Usage events with reported totals".into(),
                value: format!("{reported_total_events} / {usage_events}"),
            },
            MetricRow {
                label: "Reported total tokens (partial)".into(),
                value: reported_total_tokens.to_string(),
            },
        ])
    }
}

struct OverviewPane;

impl UiContribution for OverviewPane {
    fn build_pane(&self, snapshot: &Snapshot) -> Result<PaneModel, String> {
        Ok(PaneModel {
            title: "Overview".into(),
            rows: overview_rows(&snapshot.observations),
        })
    }
}

fn overview_rows(observations: &[Observation]) -> Vec<MetricRow> {
    let sessions = observations
        .iter()
        .filter_map(|row| {
            row.identity
                .session_id
                .as_deref()
                .map(|session| (row.harness_id.as_str(), session))
        })
        .collect::<BTreeSet<_>>()
        .len();
    let sources = observations
        .iter()
        .map(|row| row.harness_id.as_str())
        .collect::<BTreeSet<_>>()
        .len();
    let activities = observations
        .iter()
        .filter(|row| matches!(row.kind, ObservationKind::Activity { .. }))
        .count();
    let usages = observations
        .iter()
        .filter(|row| {
            matches!(
                row.kind,
                ObservationKind::Usage { .. } | ObservationKind::CreditUsage { .. }
            )
        })
        .count();
    let tools = observations
        .iter()
        .filter(|row| matches!(row.kind, ObservationKind::Tool { .. }))
        .count();
    let lifecycle = observations
        .iter()
        .filter(|row| matches!(row.kind, ObservationKind::Lifecycle { .. }))
        .count();
    let checks = observations
        .iter()
        .filter(|row| matches!(row.kind, ObservationKind::Check { .. }))
        .count();
    let messages = observations
        .iter()
        .filter(|row| matches!(row.kind, ObservationKind::Message { .. }))
        .count();
    let diagnostics = observations
        .iter()
        .filter(|row| matches!(row.kind, ObservationKind::Diagnostic { .. }))
        .count();
    let lifecycle_evidence = observations.iter().filter_map(|row| match &row.kind {
        ObservationKind::Lifecycle { state, reason_code } => {
            Some((row, state.as_str(), reason_code.as_deref()))
        }
        _ => None,
    });
    let latest_lifecycle = lifecycle_evidence
        .clone()
        .max_by_key(|(row, ..)| evidence_order(row));
    let latest_diagnostic = observations
        .iter()
        .filter_map(|row| match &row.kind {
            ObservationKind::Diagnostic { code, severity } => Some((row, code, severity)),
            _ => None,
        })
        .max_by_key(|(row, ..)| evidence_order(row))
        .map(|(row, code, severity)| {
            let scope = match row.identity.scope {
                agenturm_kernel::ObservationScope::Source => "source".to_owned(),
                agenturm_kernel::ObservationScope::Session => format!(
                    "session {}",
                    row.identity.session_id.as_deref().unwrap_or("unknown")
                ),
            };
            format!(
                "{code} · {severity} · {} · {scope}",
                row.harness_id.as_str()
            )
        })
        .unwrap_or_else(|| "none recorded".into());
    let mut rows = vec![
        MetricRow {
            label: "Sessions observed".into(),
            value: sessions.to_string(),
        },
        MetricRow {
            label: "Sources with history".into(),
            value: sources.to_string(),
        },
        MetricRow {
            label: "Activity events".into(),
            value: activities.to_string(),
        },
        MetricRow {
            label: "Usage events".into(),
            value: usages.to_string(),
        },
        MetricRow {
            label: "Tool observations".into(),
            value: tools.to_string(),
        },
        MetricRow {
            label: "Lifecycle observations".into(),
            value: lifecycle.to_string(),
        },
        MetricRow {
            label: "Check observations".into(),
            value: checks.to_string(),
        },
        MetricRow {
            label: "Message role observations".into(),
            value: messages.to_string(),
        },
        MetricRow {
            label: "Diagnostic observations".into(),
            value: diagnostics.to_string(),
        },
    ];
    if let Some((row, state, reason)) = latest_lifecycle {
        rows.extend(lifecycle_evidence_rows(
            "Latest lifecycle evidence",
            "Lifecycle turn",
            row,
            state,
            reason,
        ));
        if !is_recorded_turn_end(row, state)
            && let Some((row, state, reason)) = lifecycle_evidence
                .filter(|(row, state, _)| is_recorded_turn_end(row, state))
                .max_by_key(|(row, ..)| evidence_order(row))
        {
            rows.extend(lifecycle_evidence_rows(
                "Latest recorded turn end",
                "Ended turn",
                row,
                state,
                reason,
            ));
        }
    } else {
        rows.push(MetricRow {
            label: "Latest lifecycle evidence".into(),
            value: "none recorded".into(),
        });
    }
    if let Some((row, repository, number)) = observations
        .iter()
        .filter_map(|row| match &row.kind {
            ObservationKind::PullRequestRaised { repository, number } => {
                Some((row, repository, number))
            }
            _ => None,
        })
        .max_by_key(|(row, ..)| evidence_order(row))
    {
        rows.push(MetricRow {
            label: "Latest raised PR".into(),
            value: format!(
                "{repository}#{number} · {} · turn {}",
                row.harness_id.as_str(),
                row.identity.turn_id.as_deref().unwrap_or("not recorded")
            ),
        });
    }
    if let Some((row, relationship_kind, parent_session_id)) = observations
        .iter()
        .filter_map(|row| match &row.kind {
            ObservationKind::Relationship {
                relationship_kind,
                parent_session_id,
            } => Some((row, relationship_kind, parent_session_id)),
            _ => None,
        })
        .max_by_key(|(row, ..)| evidence_order(row))
    {
        rows.extend([
            MetricRow {
                label: "Latest session relationship".into(),
                value: format!(
                    "{} · {} · child {}",
                    relationship_kind.as_str(),
                    row.harness_id.as_str(),
                    row.identity.session_id.as_deref().unwrap_or("unknown"),
                ),
            },
            MetricRow {
                label: "Parent session".into(),
                value: parent_session_id.clone(),
            },
        ]);
    }
    if let Some((row, nanocredits)) = observations
        .iter()
        .filter_map(|row| match row.kind {
            ObservationKind::CreditUsage { nanocredits } => Some((row, nanocredits)),
            _ => None,
        })
        .max_by_key(|(row, ..)| evidence_order(row))
    {
        rows.push(MetricRow {
            label: "Latest credit usage".into(),
            value: format!(
                "{} credits · {} · session {}",
                agenturm_kernel::format_credits(nanocredits),
                row.harness_id.as_str(),
                row.identity.session_id.as_deref().unwrap_or("unknown"),
            ),
        });
    }
    rows.push(MetricRow {
        label: "Latest diagnostic".into(),
        value: latest_diagnostic,
    });
    rows
}

fn evidence_order(row: &Observation) -> (u64, &str, &str, u32) {
    (
        row.observed_at_unix_ns,
        row.harness_id.as_str(),
        row.event_id.as_str(),
        row.revision,
    )
}

fn is_recorded_turn_end(row: &Observation, state: &str) -> bool {
    row.identity.turn_id.is_some() && matches!(state, "completed" | "interrupted" | "failed")
}

fn lifecycle_evidence_rows(
    label: &str,
    turn_label: &str,
    row: &Observation,
    state: &str,
    reason: Option<&str>,
) -> [MetricRow; 2] {
    [
        MetricRow {
            label: label.into(),
            value: format!(
                "reason={} · state={} · {}/{}",
                reason.unwrap_or("not-recorded"),
                state,
                row.harness_id.as_str(),
                row.identity.session_id.as_deref().unwrap_or("source")
            ),
        },
        MetricRow {
            label: turn_label.into(),
            value: row
                .identity
                .turn_id
                .as_deref()
                .unwrap_or("not recorded")
                .to_owned(),
        },
    ]
}

fn default_cockpit_flag(flag: &str) -> bool {
    matches!(
        flag,
        "--db" | "--once" | "--new-window" | "--endpoint" | "--token-file" | "--receiver-protocol"
    )
}

pub fn parse_os_command(args: &[std::ffi::OsString]) -> Result<Command, String> {
    if args
        .first()
        .and_then(|arg| arg.to_str())
        .is_some_and(default_cockpit_flag)
    {
        let mut explicit = vec![std::ffi::OsString::from("cockpit")];
        explicit.extend_from_slice(args);
        return parse_os_command(&explicit);
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if new_window::handles(args) {
        return new_window::parse(args).map(Command::Window);
    }
    if args.first().is_some_and(|arg| arg == "run") {
        return trace_run::parse_trace_run(&args[1..]).map(Command::Run);
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if args.first().is_some_and(|arg| arg == "broker") {
        return broker_cli::parse_os(&args[1..]).map(Command::Broker);
    }
    let args = args
        .iter()
        .map(|arg| {
            arg.to_str()
                .map(str::to_owned)
                .ok_or("Agenturm options must be UTF-8")
        })
        .collect::<Result<Vec<_>, _>>()?;
    parse_command(&args)
}

pub fn parse_command(args: &[String]) -> Result<Command, String> {
    if args.first().is_some_and(|arg| default_cockpit_flag(arg)) {
        let mut explicit = vec!["cockpit".to_owned()];
        explicit.extend_from_slice(args);
        return parse_command(&explicit);
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if new_window::handles(args) {
        let original = args
            .iter()
            .map(std::ffi::OsString::from)
            .collect::<Vec<_>>();
        return new_window::parse(&original).map(Command::Window);
    }
    if args.first().is_some_and(|arg| arg == "cockpit")
        && args[1..].iter().any(|arg| arg == "--once")
    {
        return summary_cli::parse(&args[1..]).map(Command::Summary);
    }
    match args.first().map(String::as_str) {
        None => Ok(Command::Help),
        Some("--help" | "-h" | "help") if args.len() == 1 => Ok(Command::Help),
        Some("--version" | "-V" | "version") if args.len() == 1 => Ok(Command::Version),
        Some("status") if args.len() == 1 => Ok(Command::Status),
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        Some("broker") => broker_cli::parse(&args[1..]).map(Command::Broker),
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        Some("adapter") => adapter_install::parse(&args[1..]).map(Command::InstallAdapter),
        Some("attention") => attention::parse(&args[1..]).map(Command::Attention),
        Some("host") => host_cli::parse(&args[1..], false).map(Command::Host),
        Some("task") => task_cli::parse(&args[1..]).map(Command::Task),
        Some("cockpit") if args.len() == 1 => Ok(Command::Cockpit {
            db: None,
            extensions: ResolvedExtensionCatalog::default(),
        }),
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        Some("cockpit")
            if args[1..].iter().any(|arg| {
                matches!(
                    arg.as_str(),
                    "--endpoint" | "--token-file" | "--receiver-protocol"
                )
            }) =>
        {
            remote_history::parse_attach(&args[1..]).map(Command::RemoteCockpit)
        }
        Some("cockpit") => parse_inspect_options(&args[1..]).map(|options| Command::Cockpit {
            db: Some(options.db),
            extensions: options.extensions,
        }),
        Some("inspect") => parse_inspect_options(&args[1..]).map(Command::Inspect),
        Some("query") => parse_query_options(&args[1..], false),
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        Some("review") => remote_review::parse(&args[1..]),
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        Some("review") => parse_query_options(&args[1..], true),
        Some("investigate") => investigate_cli::parse(&args[1..], false).map(Command::Investigate),
        Some("backup") => parse_backup_command(&args[1..]),
        Some("restore") => parse_restore_command(&args[1..]),
        Some("prune") => {
            let (db, cutoff) = parse_db_and_option(&args[1..], "--before-unix-ns")?;
            let before_unix_ns = cutoff
                .parse::<u64>()
                .map_err(|_| "--before-unix-ns requires a Unix nanosecond timestamp".to_owned())?;
            Ok(Command::Prune { db, before_unix_ns })
        }
        Some("storage") => storage_cli::parse(&args[1..]).map(Command::Storage),
        Some("retention") => retention_cli::parse(&args[1..], false).map(Command::Retention),
        Some("content") => content_preview::parse(&args[1..]).map(Command::Content),
        Some("trace-payload") => {
            telemetry_payload_cli::parse(&args[1..]).map(Command::TracePayload)
        }
        Some("log-text") => {
            telemetry_payload_cli::parse_log_text(&args[1..]).map(Command::TracePayload)
        }
        Some("discover") => parse_discover_options(&args[1..]),
        Some("doctor") => doctor::parse(&args[1..]).map(Command::Doctor),
        Some("collect") => parse_collect_options(&args[1..]).map(Command::Collect),
        Some("capture-diagnostics") => parse_capture_diagnostics_options(&args[1..]),
        Some("service") => parse_service_options(&args[1..]).map(Command::Service),
        Some("ingest-usage") => parse_ingest_options(&args[1..], None).map(Command::Ingest),
        Some("serve-traces") => trace_receiver::parse(&args[1..]).map(Command::ServeTraces),
        Some("run") => trace_run::parse_trace_run(
            &args[1..]
                .iter()
                .map(std::ffi::OsString::from)
                .collect::<Vec<_>>(),
        )
        .map(Command::Run),
        Some("import-traces") => trace_import::parse(&args[1..]).map(Command::ImportTraces),
        Some("watch-jsonl") => span_jsonl_follow::parse(&args[1..]).map(Command::WatchJsonl),
        Some("import-jsonl") => span_jsonl_import::parse(&args[1..]).map(Command::ImportJsonl),
        Some("import-evals") => eval_import::parse(&args[1..], true).map(Command::Evals),
        Some("evals") => eval_import::parse(&args[1..], false).map(Command::Evals),
        Some("eval-detail") => eval_detail_cli::parse(&args[1..]).map(Command::EvalDetail),
        Some("ingest-codex-usage") => {
            parse_ingest_options(&args[1..], Some(CODEX_PLUGIN_ID)).map(Command::Ingest)
        }
        _ => Err(usage()),
    }
}

fn parse_capture_diagnostics_options(args: &[String]) -> Result<Command, String> {
    let usage = || {
        "usage: agenturm capture-diagnostics --db <path> [--json] [--limit <1..16384>]".to_owned()
    };
    let mut db = None;
    let mut json = false;
    let mut limit = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--json" if !json => {
                json = true;
                index += 1;
            }
            "--db" | "--limit" => {
                let flag = args[index].as_str();
                let value = args.get(index + 1).ok_or_else(usage)?;
                if value.is_empty() || value.starts_with("--") {
                    return Err(usage());
                }
                if flag == "--db" {
                    if db.replace(PathBuf::from(value)).is_some() {
                        return Err(usage());
                    }
                } else {
                    let parsed = value.parse::<usize>().map_err(|_| usage())?;
                    if parsed == 0 || parsed > capture_diagnostics::MAX_CAPTURE_DIAGNOSTICS_LIMIT {
                        return Err(usage());
                    }
                    if limit.replace(parsed).is_some() {
                        return Err(usage());
                    }
                }
                index += 2;
            }
            _ => return Err(usage()),
        }
    }
    Ok(Command::CaptureDiagnostics(
        capture_diagnostics::CaptureDiagnosticsOptions {
            db: db.ok_or_else(usage)?,
            json,
            limit: limit.unwrap_or(capture_diagnostics::DEFAULT_CAPTURE_DIAGNOSTICS_LIMIT),
        },
    ))
}

fn parse_discover_options(mut args: &[String]) -> Result<Command, String> {
    let mut follow = false;
    let mut sessions_per_harness = None;
    while let Some((flag, rest)) = args.split_first() {
        args = rest;
        match flag.as_str() {
            "--follow" if !follow => follow = true,
            "--sessions-per-harness" if sessions_per_harness.is_none() => {
                let (limit, rest) = args.split_first().ok_or_else(usage)?;
                sessions_per_harness = Some(
                    limit
                        .parse::<usize>()
                        .ok()
                        .filter(|limit| (1..=discovery::MAX_SESSIONS_PER_HARNESS).contains(limit))
                        .ok_or_else(usage)?,
                );
                args = rest;
            }
            _ => return Err(usage()),
        }
    }
    Ok(Command::Discover {
        sessions_per_harness: sessions_per_harness
            .unwrap_or(discovery::DEFAULT_SESSIONS_PER_HARNESS),
        follow,
    })
}

pub fn execute_service(action: &ServiceCommand) -> Result<String, String> {
    #[cfg(target_os = "linux")]
    {
        execute_systemd_service(action)
    }
    #[cfg(target_os = "macos")]
    {
        execute_launchd_service(action)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = action;
        Err("Agenturm managed background collection is unavailable on this platform; use the foreground cockpit".into())
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn prepare_service_spec(
    config: &std::path::Path,
    db: &std::path::Path,
    interval_ms: u64,
) -> Result<ServiceSpec, String> {
    let config = std::fs::canonicalize(config)
        .map_err(|error| format!("resolve collection config failed: {error}"))?;
    let validated = load_collection_config(&config)?;
    let executable = std::env::current_exe()
        .map_err(|error| format!("resolve Agenturm executable failed: {error}"))?;
    let database = absolute_database_path(db)?;
    validate_service_database_isolation(&database, &validated.sources)?;
    if let Some(follow) = &validated.follow {
        validate_source_root_isolation(&database, follow.selection.roots())?;
    }
    let database = prepare_database_path(&database)?;
    Ok(ServiceSpec {
        executable,
        collection_config: config,
        database,
        interval_ms,
        otlp_port: trace_receiver::collector_port()?,
    })
}

#[cfg(target_os = "linux")]
fn execute_systemd_service(action: &ServiceCommand) -> Result<String, String> {
    let unit_directory = systemd_user_unit_directory()?;
    let mut manager = Systemctl;
    match action {
        ServiceCommand::Install {
            config,
            db,
            interval_ms,
        } => {
            let spec = prepare_service_spec(config, db, *interval_ms)?;
            let path = install_user_service(&spec, &unit_directory, &mut manager)?;
            Ok(format!(
                "Installed and started Agenturm user service at {}.\n",
                path.display()
            ))
        }
        ServiceCommand::Uninstall => {
            uninstall_user_service(&unit_directory, &mut manager)?;
            Ok("Stopped and uninstalled Agenturm user service.\n".into())
        }
        ServiceCommand::Status => status_user_service(&mut manager),
    }
}

#[cfg(target_os = "macos")]
fn execute_launchd_service(action: &ServiceCommand) -> Result<String, String> {
    let directory = launch_agents_directory()?;
    let domain = current_gui_domain()?;
    let mut manager = Launchctl;
    match action {
        ServiceCommand::Install {
            config,
            db,
            interval_ms,
        } => {
            let spec = prepare_service_spec(config, db, *interval_ms)?;
            let path = install_user_launch_agent(&spec, &directory, &domain, &mut manager)?;
            Ok(format!(
                "Installed and started Agenturm user service at {}.\n",
                path.display()
            ))
        }
        ServiceCommand::Uninstall => {
            uninstall_user_launch_agent(&directory, &domain, &mut manager)?;
            Ok("Stopped and uninstalled Agenturm user service.\n".into())
        }
        ServiceCommand::Status => status_user_launch_agent(&domain, &mut manager),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn validate_service_database_isolation(
    database: &std::path::Path,
    sources: &[ConfiguredSource],
) -> Result<(), String> {
    validate_source_root_isolation(
        database,
        sources.iter().map(|source| source.source_root.as_path()),
    )
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn validate_source_root_isolation<'a>(
    database: &std::path::Path,
    roots: impl IntoIterator<Item = &'a std::path::Path>,
) -> Result<(), String> {
    let database_directory = database
        .parent()
        .ok_or_else(|| "database path must have a parent directory".to_owned())?;
    let database_directory = canonicalize_with_missing_suffix(database_directory)?;
    for root in roots {
        let source_root = canonicalize_with_missing_suffix(root)?;
        if database_directory.starts_with(&source_root)
            || source_root.starts_with(&database_directory)
        {
            return Err(
                "database directory and configured source roots must not overlap; the service grants its database directory write access".into(),
            );
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn systemd_user_unit_directory() -> Result<PathBuf, String> {
    let config_home = match std::env::var_os("XDG_CONFIG_HOME") {
        Some(path) => {
            let path = PathBuf::from(path);
            if !path.is_absolute() {
                return Err("XDG_CONFIG_HOME must be an absolute path".into());
            }
            path
        }
        None => {
            let home = std::env::var_os("HOME")
                .ok_or_else(|| "HOME is unavailable; set XDG_CONFIG_HOME".to_owned())?;
            PathBuf::from(home).join(".config")
        }
    };
    Ok(config_home.join("systemd").join("user"))
}

#[cfg(target_os = "macos")]
fn launch_agents_directory() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").ok_or_else(|| {
        "HOME is unavailable; set HOME to the logged-in user's home directory".to_owned()
    })?;
    let home = PathBuf::from(home);
    if !home.is_absolute() {
        return Err("HOME must be an absolute path for the user LaunchAgents directory".into());
    }
    if home
        .to_str()
        .is_some_and(|value| value.chars().any(char::is_control))
    {
        return Err("HOME cannot contain control characters".into());
    }
    Ok(home.join("Library").join("LaunchAgents"))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn managed_service_directory() -> Result<PathBuf, String> {
    #[cfg(target_os = "linux")]
    {
        systemd_user_unit_directory()
    }
    #[cfg(target_os = "macos")]
    {
        launch_agents_directory()
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn installed_service_config(
    database: &std::path::Path,
    directory: &std::path::Path,
) -> Option<PathBuf> {
    let database = absolute_database_path(database).ok()?;
    #[cfg(target_os = "linux")]
    {
        agenturm_service::cockpit_service_config(&database, directory)
    }
    #[cfg(target_os = "macos")]
    {
        agenturm_service::cockpit_launch_agent_config(&database, directory)
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn start_cockpit_user_service(database: &std::path::Path) -> Result<PathBuf, String> {
    let directory = managed_service_directory()?;
    #[cfg(target_os = "linux")]
    {
        let mut manager = Systemctl;
        agenturm_service::start_cockpit_user_service(database, &directory, &mut manager)
    }
    #[cfg(target_os = "macos")]
    {
        let database = absolute_database_path(database)?;
        let domain = current_gui_domain()?;
        let mut manager = Launchctl;
        start_cockpit_launch_agent(&database, &directory, &domain, &mut manager)
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn absolute_database_path(path: &std::path::Path) -> Result<PathBuf, String> {
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()
            .map_err(|error| format!("resolve working directory failed: {error}"))?
            .join(path)
    };
    if absolute.exists() {
        if !absolute.is_file() {
            return Err("database path is not a regular file".into());
        }
        std::fs::canonicalize(absolute)
            .map_err(|error| format!("resolve database file failed: {error}"))
    } else {
        canonicalize_with_missing_suffix(&absolute)
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn prepare_database_path(path: &std::path::Path) -> Result<PathBuf, String> {
    let name = path
        .file_name()
        .ok_or_else(|| "database path must name a file".to_owned())?;
    let parent = path
        .parent()
        .ok_or_else(|| "database path must have a parent directory".to_owned())?;
    std::fs::create_dir_all(parent)
        .map_err(|error| format!("create database directory failed: {error}"))?;
    let parent = std::fs::canonicalize(parent)
        .map_err(|error| format!("resolve database directory failed: {error}"))?;
    let prepared = parent.join(name);
    if prepared.exists() {
        if !prepared.is_file() {
            return Err("database path is not a regular file".into());
        }
        std::fs::canonicalize(prepared)
            .map_err(|error| format!("resolve database file failed: {error}"))
    } else {
        Ok(prepared)
    }
}

fn parse_service_options(args: &[String]) -> Result<ServiceCommand, String> {
    match args.first().map(String::as_str) {
        Some("install") => {
            let mut config = None;
            let mut db = None;
            let mut interval_ms = None;
            let mut index = 1;
            while index < args.len() {
                let key = args[index].as_str();
                let value = args
                    .get(index + 1)
                    .filter(|value| !value.is_empty() && !value.starts_with("--"))
                    .ok_or_else(usage)?;
                let slot = match key {
                    "--config" => &mut config,
                    "--db" => &mut db,
                    "--interval-ms" => &mut interval_ms,
                    _ => return Err(usage()),
                };
                if slot.replace(value.clone()).is_some() {
                    return Err(format!("duplicate option {key}\n{}", usage()));
                }
                index += 2;
            }
            let interval_ms = interval_ms
                .map(|value| value.parse::<u64>().map_err(|_| usage()))
                .transpose()?
                .unwrap_or(2_000);
            if !(100..=60_000).contains(&interval_ms) {
                return Err("service interval must be between 100 and 60000 milliseconds".into());
            }
            Ok(ServiceCommand::Install {
                config: PathBuf::from(config.ok_or_else(usage)?),
                db: PathBuf::from(db.ok_or_else(usage)?),
                interval_ms,
            })
        }
        Some("uninstall") if args.len() == 1 => Ok(ServiceCommand::Uninstall),
        Some("status") if args.len() == 1 => Ok(ServiceCommand::Status),
        _ => Err(usage()),
    }
}

fn parse_collect_options(args: &[String]) -> Result<ConfiguredCollectOptions, String> {
    let mut config = None;
    let mut db = None;
    let mut watch = false;
    let mut interval_ms = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--config" | "--db" | "--interval-ms" => {
                let key = args[index].as_str();
                let value = args
                    .get(index + 1)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(usage)?;
                if value.starts_with("--") {
                    return Err(usage());
                }
                let slot = match key {
                    "--config" => &mut config,
                    "--db" => &mut db,
                    "--interval-ms" => &mut interval_ms,
                    _ => unreachable!(),
                };
                if slot.replace(value.clone()).is_some() {
                    return Err(format!("duplicate option {key}\n{}", usage()));
                }
                index += 2;
            }
            "--watch" if !watch => {
                watch = true;
                index += 1;
            }
            _ => return Err(usage()),
        }
    }
    if interval_ms.is_some() && !watch {
        return Err("--interval-ms requires --watch".into());
    }
    let watch_interval = if watch {
        let interval_ms = interval_ms
            .map(|value| value.parse::<u64>().map_err(|_| usage()))
            .transpose()?
            .unwrap_or(2_000);
        if !(100..=60_000).contains(&interval_ms) {
            return Err("watch interval must be between 100 and 60000 milliseconds".into());
        }
        Some(Duration::from_millis(interval_ms))
    } else {
        None
    };
    Ok(ConfiguredCollectOptions {
        config: PathBuf::from(config.ok_or_else(usage)?),
        db: PathBuf::from(db.ok_or_else(usage)?),
        watch_interval,
    })
}

fn parse_inspect_options(args: &[String]) -> Result<InspectOptions, String> {
    let mut db = None;
    let mut extension_catalog = None;
    let mut selected_extensions = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let key = args[index].as_str();
        match key {
            "--db" | "--extension-catalog" | "--extension" => {
                let value = args
                    .get(index + 1)
                    .filter(|value| !value.is_empty() && !value.starts_with("--"))
                    .ok_or_else(usage)?;
                match key {
                    "--db" => {
                        if db.replace(PathBuf::from(value)).is_some() {
                            return Err("duplicate option --db\n".to_owned() + &usage());
                        }
                    }
                    "--extension-catalog" => {
                        if extension_catalog.replace(PathBuf::from(value)).is_some() {
                            return Err(
                                "duplicate option --extension-catalog\n".to_owned() + &usage()
                            );
                        }
                    }
                    "--extension" => {
                        if selected_extensions.len() == MAX_ENABLED_PROCESS_EXTENSIONS {
                            return Err(format!(
                                "at most {MAX_ENABLED_PROCESS_EXTENSIONS} extensions may be selected"
                            ));
                        }
                        selected_extensions.push(value.clone());
                    }
                    _ => unreachable!(),
                }
                index += 2;
            }
            _ => return Err(usage()),
        }
    }

    let extensions = match (extension_catalog, selected_extensions.is_empty()) {
        (None, true) => ResolvedExtensionCatalog::default(),
        (None, false) => {
            return Err("--extension requires --extension-catalog".into());
        }
        (Some(_), true) => {
            return Err("--extension-catalog requires at least one --extension".into());
        }
        (Some(catalog), false) => load_process_extension_catalog(&catalog, &selected_extensions)?,
    };
    Ok(InspectOptions {
        db: db.ok_or_else(usage)?,
        extensions,
    })
}

fn load_process_extension_catalog(
    path: &std::path::Path,
    selected_ids: &[String],
) -> Result<ResolvedExtensionCatalog, String> {
    load_process_extension_selection(path, Some(selected_ids))
}

fn load_process_extension_selection(
    path: &std::path::Path,
    explicit_ids: Option<&[String]>,
) -> Result<ResolvedExtensionCatalog, String> {
    let catalog_path = match std::fs::canonicalize(path) {
        Ok(path) => path,
        Err(error) if explicit_ids.is_none() && error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ResolvedExtensionCatalog::default());
        }
        Err(_) => return Err("cannot resolve extension catalog path".into()),
    };
    let metadata = std::fs::metadata(&catalog_path)
        .map_err(|_| "cannot inspect extension catalog".to_owned())?;
    if !metadata.is_file() {
        return Err("extension catalog must be a regular file".into());
    }
    let file = File::open(&catalog_path).map_err(|_| "cannot open extension catalog".to_owned())?;
    let mut bytes = Vec::new();
    file.take(MAX_PLUGIN_CATALOG_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "cannot read extension catalog".to_owned())?;
    if bytes.len() as u64 > MAX_PLUGIN_CATALOG_BYTES {
        return Err("extension catalog exceeds the 64 KiB limit".into());
    }
    let catalog: ProcessExtensionCatalogFile = serde_json::from_slice(&bytes)
        .map_err(|_| "extension catalog is invalid JSON".to_owned())?;
    let selected_ids = explicit_ids.unwrap_or(&catalog.enabled);
    if catalog.version != 1
        || (!selected_ids.is_empty() && catalog.extensions.is_empty())
        || catalog.extensions.len() > MAX_PROCESS_EXTENSION_CATALOG_ENTRIES
    {
        return Err("unsupported or invalid extension catalog size/version".into());
    }
    if selected_ids.len() > MAX_ENABLED_PROCESS_EXTENSIONS
        || (explicit_ids.is_some() && selected_ids.is_empty())
    {
        return Err(format!(
            "select 1 to {MAX_ENABLED_PROCESS_EXTENSIONS} process extensions"
        ));
    }
    let mut selected = Vec::with_capacity(selected_ids.len());
    let mut selected_set = BTreeSet::new();
    for selected_id in selected_ids {
        let id = ExtensionId::parse(selected_id.clone())
            .map_err(|_| "invalid extension plugin ID in selection".to_owned())?;
        if !selected_set.insert(id.clone()) {
            return Err(format!("duplicate extension selection: {selected_id}"));
        }
        selected.push(id);
    }

    let base = catalog_path
        .parent()
        .ok_or_else(|| "extension catalog has no parent directory".to_owned())?;
    let selected_strings = selected
        .iter()
        .map(|id| id.as_str())
        .collect::<BTreeSet<_>>();
    let mut entries = BTreeMap::new();
    let mut seen_ids = BTreeSet::new();
    for entry in catalog.extensions {
        let plugin_id = ExtensionId::parse(entry.plugin_id.clone())
            .map_err(|_| "extension catalog contains an invalid plugin ID".to_owned())?;
        if !seen_ids.insert(plugin_id.clone()) {
            return Err(format!(
                "extension catalog contains duplicate plugin ID: {}",
                plugin_id.as_str()
            ));
        }
        if entry.protocol != 1 {
            return Err(format!(
                "unsupported process extension protocol for {}",
                plugin_id.as_str()
            ));
        }
        if entry.sha256.len() != 64
            || !entry
                .sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(format!(
                "invalid SHA-256 for process extension {}",
                plugin_id.as_str()
            ));
        }

        let features = entry.features.iter().cloned().collect::<BTreeSet<_>>();
        if features.len() != entry.features.len()
            || !features.contains("capability/1")
            || features
                .iter()
                .any(|feature| !matches!(feature.as_str(), "capability/1" | "ui-contribution/1"))
        {
            return Err(format!(
                "invalid process extension features for {}",
                plugin_id.as_str()
            ));
        }

        let grants = entry.grants.iter().cloned().collect::<BTreeSet<_>>();
        if grants.len() != entry.grants.len()
            || grants.iter().any(|grant| {
                !matches!(
                    grant.as_str(),
                    "usage" | "message-role" | "tool" | "check" | "lifecycle" | "diagnostic"
                )
            })
        {
            return Err(format!(
                "invalid process extension grants for {}",
                plugin_id.as_str()
            ));
        }
        if entry.executable.as_os_str().is_empty()
            || entry.executable.to_string_lossy().len() > 4_096
        {
            return Err(format!(
                "invalid executable path for process extension {}",
                plugin_id.as_str()
            ));
        }
        let executable = if entry.executable.is_absolute() {
            entry.executable
        } else {
            base.join(entry.executable)
        };
        if !executable.is_absolute() || executable.to_string_lossy().len() > 4_096 {
            return Err(format!(
                "invalid executable path for process extension {}",
                plugin_id.as_str()
            ));
        }

        if selected_strings.contains(plugin_id.as_str()) {
            let executable = std::fs::canonicalize(&executable).map_err(|_| {
                format!(
                    "cannot resolve executable for process extension {}",
                    plugin_id.as_str()
                )
            })?;
            let metadata = std::fs::metadata(&executable).map_err(|_| {
                format!(
                    "cannot inspect executable for process extension {}",
                    plugin_id.as_str()
                )
            })?;
            if !metadata.is_file() || metadata.len() > MAX_PROCESS_EXTENSION_ARTIFACT_BYTES {
                return Err(format!(
                    "executable for process extension {} must be a regular file no larger than 64 MiB",
                    plugin_id.as_str()
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if metadata.permissions().mode() & 0o111 == 0 {
                    return Err(format!(
                        "executable for process extension {} is not executable",
                        plugin_id.as_str()
                    ));
                }
            }
            entries.insert(
                plugin_id.clone(),
                ResolvedProcessExtension {
                    plugin_id,
                    executable,
                    sha256: entry.sha256,
                    protocol: entry.protocol,
                    features,
                    grants,
                },
            );
        }
    }

    let mut extensions = Vec::with_capacity(selected.len());
    for id in selected {
        let extension = entries.remove(&id).ok_or_else(|| {
            format!(
                "selected extension is not present in catalog: {}",
                id.as_str()
            )
        })?;
        extensions.push(extension);
    }
    Ok(ResolvedExtensionCatalog { extensions })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn default_cockpit_extensions(
    config_home: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> Result<ResolvedExtensionCatalog, String> {
    use std::path::Path;

    let base = config_home
        .map(Path::new)
        .filter(|path| path.is_absolute())
        .map(Path::to_owned)
        .or_else(|| {
            home.map(Path::new)
                .filter(|path| path.is_absolute())
                .map(|path| path.join(".config"))
        });
    match base {
        Some(base) => load_process_extension_selection(
            &base.join("agenturm-rust").join("extensions.json"),
            None,
        ),
        None => Ok(ResolvedExtensionCatalog::default()),
    }
}

fn parse_query_options(args: &[String], review: bool) -> Result<Command, String> {
    let usage = || {
        if review {
            "usage: agenturm review --db <path> --harness-id <id> --session-id <id> (--turn-id <id> | --turn-of-trace <trace-id> --trace-source-id <id>) [--worker-id <id>] [--linked-traces] [--format text|json|markdown|html] [--output <new-directory>] [query paging options]".to_owned()
        } else {
            self::usage()
        }
    };
    let mut db = None;
    let mut harness_id = None;
    let mut session_id = None;
    let mut turn_id = None;
    let mut worker_id = None;
    let mut trace_id = None;
    let mut standalone_trace_id = None;
    let mut trace_source_id = None;
    let mut linked_traces = false;
    let mut format = None;
    let mut output = None;
    let mut before_timestamp = None;
    let mut before_harness = None;
    let mut before_event = None;
    let mut before_revision = None;
    let mut before_snapshot_id = None;
    let mut limit = None;
    let mut index = 0;
    while index < args.len() {
        let key = &args[index];
        if review && key == "--linked-traces" {
            if linked_traces {
                return Err(usage());
            }
            linked_traces = true;
            index += 1;
            continue;
        }
        let value = args.get(index + 1).ok_or_else(usage)?;
        if value.starts_with("--") || value.is_empty() {
            return Err(usage());
        }
        let slot = match key.as_str() {
            "--db" => &mut db,
            "--harness-id" => &mut harness_id,
            "--session-id" => &mut session_id,
            "--turn-id" if review => &mut turn_id,
            "--worker-id" if review => &mut worker_id,
            "--trace-id" if review => &mut standalone_trace_id,
            "--turn-of-trace" if review => &mut trace_id,
            "--trace-source-id" if review => &mut trace_source_id,
            "--format" if review => &mut format,
            "--output" if review => &mut output,
            "--before-timestamp-ns" => &mut before_timestamp,
            "--before-harness-id" => &mut before_harness,
            "--before-event-id" => &mut before_event,
            "--before-revision" => &mut before_revision,
            "--snapshot-id" => &mut before_snapshot_id,
            "--limit" => &mut limit,
            _ => return Err(usage()),
        };
        if slot.replace(value.clone()).is_some() {
            return Err(format!("duplicate option {key}\n{}", usage()));
        }
        index += 2;
    }
    let before_parts = [
        before_timestamp.as_ref(),
        before_harness.as_ref(),
        before_event.as_ref(),
        before_revision.as_ref(),
    ];
    let snapshot_id = before_snapshot_id
        .as_deref()
        .map(|value| value.parse::<ReadSnapshot>().map_err(|_| usage()))
        .transpose()?;
    let before = if before_parts.iter().all(Option::is_none) {
        None
    } else if before_parts.iter().all(Option::is_some) {
        let snapshot_id = snapshot_id.ok_or_else(usage)?;
        Some(ObservationPosition {
            observed_at_unix_ns: before_timestamp
                .as_deref()
                .and_then(|value| value.parse().ok())
                .ok_or_else(usage)?,
            harness_id: before_harness.ok_or_else(usage)?,
            event_id: before_event.ok_or_else(usage)?,
            revision: before_revision
                .as_deref()
                .and_then(|value| value.parse().ok())
                .ok_or_else(usage)?,
            snapshot_id,
        })
    } else {
        return Err(usage());
    };
    let limit = limit
        .map(|value| value.parse::<usize>().map_err(|_| usage()))
        .transpose()?
        .unwrap_or(500);
    if limit == 0 || limit > MAX_DURABLE_SNAPSHOT_OBSERVATIONS {
        return Err(usage());
    }
    if standalone_trace_id.is_some() {
        if harness_id.is_some() || linked_traces {
            return Err(usage());
        }
        harness_id = trace_source_id.clone();
    }
    let query = HistoryQueryOptions {
        db: PathBuf::from(db.ok_or_else(usage)?),
        harness_id,
        session_id,
        before,
        snapshot_id,
        limit,
    };
    if review {
        let anchor = match (turn_id, trace_id, trace_source_id, standalone_trace_id) {
            (None, None, Some(_), Some(trace_id)) => ReviewAnchor::StandaloneTrace {
                trace_id: trace_id.to_ascii_lowercase(),
                worker_id,
            },
            (Some(turn_id), None, None, None) => ReviewAnchor::Turn { turn_id, worker_id },
            (None, Some(trace_id), Some(trace_source_id), None) => ReviewAnchor::Trace {
                trace_id: trace_id.to_ascii_lowercase(),
                trace_source_id,
                expected_worker_id: worker_id,
            },
            _ => return Err(usage()),
        };
        if query.harness_id.is_none() || query.session_id.is_none() {
            return Err(usage());
        }
        Ok(Command::Review {
            query,
            selection: ReviewSelection {
                anchor,
                linked_traces,
            },
            output: ReviewOutput {
                format: format
                    .as_deref()
                    .map(review_receipt::ReviewFormat::parse)
                    .transpose()?,
                directory: output.map(PathBuf::from),
            },
        })
    } else {
        Ok(Command::Query(query))
    }
}

fn parse_ingest_options(
    args: &[String],
    default_plugin_id: Option<&str>,
) -> Result<IngestOptions, String> {
    let mut plugin_id = default_plugin_id.map(str::to_owned);
    let mut plugin_host = None;
    let mut adapter = None;
    let mut source_root = None;
    let mut db = None;
    let mut source_id = None;
    let mut index = 0;
    while index < args.len() {
        let key = &args[index];
        let value = args.get(index + 1).ok_or_else(usage)?;
        if value.starts_with("--") {
            return Err(usage());
        }
        let slot = match key.as_str() {
            "--plugin-id" => &mut plugin_id,
            "--plugin-host" => &mut plugin_host,
            "--adapter" => &mut adapter,
            "--source-root" => &mut source_root,
            "--db" => &mut db,
            "--source-id" => &mut source_id,
            _ => return Err(usage()),
        };
        if slot.replace(value.clone()).is_some() {
            return Err(format!("duplicate option {key}\n{}", usage()));
        }
        index += 2;
    }
    Ok(IngestOptions {
        plugin_id: plugin_id.ok_or_else(usage)?,
        plugin_host: PathBuf::from(plugin_host.ok_or_else(usage)?),
        adapter: PathBuf::from(adapter.ok_or_else(usage)?),
        source_root: PathBuf::from(source_root.ok_or_else(usage)?),
        db: PathBuf::from(db.ok_or_else(usage)?),
        source_id: source_id.ok_or_else(usage)?,
    })
}

fn usage() -> String {
    "usage: agenturm [--help|--version|status] | agenturm cockpit [--db <path> [--extension-catalog <json-path> --extension <plugin-id> ...]] | agenturm inspect --db <path> [--extension-catalog <json-path> --extension <plugin-id> ...] | agenturm query --db <path> [--harness-id <id>] [--session-id <id>] [--limit <1..16384>] [--snapshot-id <id>] [--before-timestamp-ns <ns> --before-harness-id <id> --before-event-id <id> --before-revision <n>] | agenturm backup --db <path> [--output <new-path>|--bundle <new-directory> [--compact-v4]] | agenturm restore --bundle <directory> --output <new-directory> [--compact-v4] | agenturm prune --db <path> --before-unix-ns <ns> | agenturm discover [--follow] [--sessions-per-harness <1..8>] | agenturm doctor [--json] [--db <path>] [--config <json-path>] | agenturm collect --config <json-path> --db <path> [--watch [--interval-ms <100..60000>]] | agenturm capture-diagnostics --db <path> [--json] [--limit <1..16384>] | agenturm service install --config <json-path> --db <path> [--interval-ms <100..60000>] | agenturm service status | agenturm service uninstall | agenturm ingest-usage --plugin-id <id> --plugin-host <absolute-path> --adapter <absolute-path> --source-root <absolute-path> --db <path> --source-id <id> | agenturm ingest-codex-usage --plugin-host <absolute-path> --adapter <absolute-path> --source-root <absolute-path> --db <path> --source-id <id>".into()
}

fn parse_backup_command(args: &[String]) -> Result<Command, String> {
    let (compact_v4, stripped) = split_optional_flag(args, "--compact-v4")?;
    let args = if compact_v4 {
        stripped.as_slice()
    } else {
        args
    };
    if compact_v4 {
        let (db, output) = parse_db_and_option(args, "--bundle")?;
        return Ok(Command::BackupWorkspace {
            db,
            output: output.into(),
            compact_v4: true,
        });
    }
    if let Ok((db, output)) = parse_db_and_option(args, "--bundle") {
        return Ok(Command::BackupWorkspace {
            db,
            output: output.into(),
            compact_v4: false,
        });
    }
    let (db, output) = parse_db_and_option(args, "--output")?;
    Ok(Command::Backup {
        db,
        output: output.into(),
    })
}

fn parse_restore_command(args: &[String]) -> Result<Command, String> {
    let (compact_v4, stripped) = split_optional_flag(args, "--compact-v4")?;
    let args = if compact_v4 {
        stripped.as_slice()
    } else {
        args
    };
    let (bundle, output) = parse_two_options(args, "--bundle", "--output")?;
    Ok(Command::RestoreWorkspace {
        bundle: bundle.into(),
        output: output.into(),
        compact_v4,
    })
}

fn split_optional_flag(args: &[String], flag: &str) -> Result<(bool, Vec<String>), String> {
    let mut found = false;
    let mut remaining = Vec::with_capacity(args.len());
    for arg in args {
        if arg == flag {
            if found {
                return Err(format!("duplicate option {flag}\n{}", usage()));
            }
            found = true;
        } else {
            remaining.push(arg.clone());
        }
    }
    Ok((found, remaining))
}

fn parse_db_and_option<'a>(args: &'a [String], option: &str) -> Result<(PathBuf, &'a str), String> {
    let (db, value) = parse_two_options(args, "--db", option)?;
    Ok((db.into(), value))
}

fn parse_two_options<'a>(
    args: &'a [String],
    first_option: &str,
    second_option: &str,
) -> Result<(&'a str, &'a str), String> {
    let [first, first_value, second, second_value] = args else {
        return Err(usage());
    };
    let (left, right) = match (first.as_str(), second.as_str()) {
        (first, second) if first == first_option && second == second_option => {
            (first_value, second_value)
        }
        (first, second) if first == second_option && second == first_option => {
            (second_value, first_value)
        }
        _ => return Err(usage()),
    };
    if [left, right]
        .iter()
        .any(|item| item.is_empty() || item.starts_with("--"))
    {
        return Err(usage());
    }
    Ok((left, right))
}

pub fn execute_backup(db: &std::path::Path, output: &std::path::Path) -> Result<(), String> {
    let store = Store::open_read_only(db).map_err(|error| format!("open store failed: {error}"))?;
    store.backup_to(output).map_err(|error| error.to_string())
}

pub fn execute_backup_workspace(
    db: &std::path::Path,
    output: &std::path::Path,
) -> Result<(), String> {
    Store::backup_workspace_bundle(db, output).map_err(|error| error.to_string())
}

pub fn execute_restore_workspace(
    bundle: &std::path::Path,
    output: &std::path::Path,
) -> Result<(), String> {
    Store::restore_workspace_bundle(bundle, output).map_err(|error| error.to_string())
}

/// Publishes a workspace bundle from an explicit compact-v4 history. This is
/// separate from the legacy path and never auto-detects or converts formats.
pub fn execute_backup_workspace_v4(
    db: &std::path::Path,
    output: &std::path::Path,
) -> Result<(), String> {
    CompactStore::backup_workspace_bundle_v4(db, output).map_err(|error| error.to_string())
}

/// Restores an explicit compact-v4 workspace bundle to a fresh private
/// directory. Pre-backup content grants are revoked and the read incarnation
/// is renewed by the store restore path.
pub fn execute_restore_workspace_v4(
    bundle: &std::path::Path,
    output: &std::path::Path,
) -> Result<(), String> {
    CompactStore::restore_workspace_bundle_v4(bundle, output).map_err(|error| error.to_string())
}

pub fn execute_prune(db: &std::path::Path, before_unix_ns: u64) -> Result<String, String> {
    if !db.is_file() {
        return Err("retention requires an existing observation database".into());
    }
    let mut store =
        Store::open_collector(db).map_err(|error| format!("open store failed: {error}"))?;
    let outcome = store
        .prune_observations_before(before_unix_ns)
        .map_err(|error| error.to_string())?;
    Ok(format!(
        "Removed {} observation(s) before {} ns. Restart history queries from the newest page.\n",
        outcome.removed_observations, outcome.cutoff_unix_ns
    ))
}

pub fn execute_inspect(db_path: &std::path::Path) -> Result<Snapshot, String> {
    let store =
        Store::open_read_only(db_path).map_err(|error| format!("open store failed: {error}"))?;
    let mut app = AgenturmApp::default_composition();
    Ok(app.refresh_history_query(&store, ObservationQuery::latest(INSPECT_PAGE_SIZE)))
}

pub fn execute_cockpit(db: Option<&std::path::Path>) -> Result<ExitCode, String> {
    execute_cockpit_with_extensions(db, ResolvedExtensionCatalog::default())
}

pub fn execute_cockpit_with_extensions(
    db: Option<&std::path::Path>,
    extensions: ResolvedExtensionCatalog,
) -> Result<ExitCode, String> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let extensions = if db.is_none() && extensions.extensions.is_empty() {
        default_cockpit_extensions(
            std::env::var_os("XDG_CONFIG_HOME").as_deref(),
            std::env::var_os("HOME").as_deref(),
        )?
    } else {
        extensions
    };
    let mut app = AgenturmApp::default_composition();
    install_process_extensions(&mut app, &extensions)?;
    // Report an invalid explicit archive before entering the terminal, and
    // reuse that validated read-only connection for the first Home request
    // instead of paying a second schema validation on the startup path.
    let decision_home = agenturm_ui::decision_home_enabled(true);
    let archive_database = db.and_then(roster_refresh::database_stamp);
    let archive = db
        .map(Store::open_read_only)
        .transpose()
        .map_err(|error| format!("open store failed: {error}"))?;
    let roster_changed = Arc::new(agenturm_ui::RosterWakeSignal::default());
    // Share startup and the watcher, not a history connection or loader queue.
    let startup = std::sync::OnceLock::new();
    let history_watch = std::sync::OnceLock::new();
    let open = || {
        let startup = startup
            .get_or_init(|| cockpit_startup::prepare_cockpit_store(db))
            .as_ref()
            .map_err(Clone::clone)?;
        // A separate SQLite connection sees commits from either collector.
        // Periodic roster refresh still works if the watcher cannot start.
        history_watch.get_or_init(|| {
            let signal = Arc::clone(&roster_changed);
            history_change_watch::HistoryChangeWatch::start(&startup.db, move || signal.raise())
        });
        Ok::<_, String>(startup)
    };
    let lane = |mut app: AgenturmApp,
                initial: Option<(Store, Option<roster_refresh::DatabaseStamp>)>| {
        let (mut store, mut database) = match initial {
            Some((store, database)) => (Some(store), database),
            None => (None, None),
        };
        move |request: WorkspaceRequest,
              cancel: Arc<AtomicBool>,
              publish: &mut dyn FnMut(WorkspaceResponse) -> bool| {
            let startup = open()?;
            if cancel.load(Ordering::Acquire) {
                return Err("History read cancelled".into());
            }
            let request = match request {
                WorkspaceRequest::Work(command)
                    if cockpit_workflows::is_prompt_command(&command) =>
                {
                    return startup.prompt(command).map(WorkspaceResponse::Work);
                }
                WorkspaceRequest::History {
                    selection: HistorySelection::PermissionTimeline(mut route),
                    before,
                    include_reviews,
                } if db.is_some() => {
                    route.live = false;
                    WorkspaceRequest::History {
                        selection: HistorySelection::PermissionTimeline(route),
                        before,
                        include_reviews,
                    }
                }
                request => request,
            };
            let current_database = roster_refresh::database_stamp(&startup.db);
            if store.is_none() || database != current_database {
                store = Some(
                    Store::open_read_only(&startup.db)
                        .map_err(|error| format!("Open history failed: {error}"))?,
                );
                database = current_database;
            }
            let native_sources = matches!(
                request,
                WorkspaceRequest::Sessions(_)
                    | WorkspaceRequest::MoreRequests(_)
                    | WorkspaceRequest::Work(
                        agenturm_ui::WorkCommand::RequestActions(_)
                            | agenturm_ui::WorkCommand::Locate(_)
                            | agenturm_ui::WorkCommand::WorkflowResume(_)
                    )
                    | WorkspaceRequest::History { .. }
            )
            .then(|| {
                startup
                    .source_authority()
                    .or_else(|| native_session_context::configured_sources(&startup.db))
            })
            .flatten();
            store
                .as_ref()
                .expect("history opened")
                .with_read_cancellation(Arc::clone(&cancel), |store| {
                    workspace_response_with_sources(
                        &mut app,
                        store,
                        &startup.db,
                        request,
                        || startup.notice(),
                        native_sources.as_ref(),
                        publish,
                        &cancel,
                    )
                })
                .map(|response| bind_roster_file(response, &startup.db, database))
        }
    };
    let ui_stop = Arc::new(AtomicBool::new(false));
    // The default decision Home starts on the foreground lane, so hand it
    // the already validated archive connection. Classic Home starts on the
    // roster refresh lane and keeps the archive there; whichever lane does
    // not receive it opens its own connection lazily if it is ever used.
    let (foreground_seed, initial_roster_store, initial_roster_database) = if decision_home {
        (archive.map(|store| (store, archive_database)), None, None)
    } else {
        (None, archive, archive_database)
    };
    let mut commands = lane(AgenturmApp::default_composition(), None);
    let foreground = lane(app, foreground_seed);
    let mut roster_store = initial_roster_store;
    let mut roster_database = initial_roster_database;
    let mut roster_revision = None;
    let mut first_roster = true;
    let exit = agenturm_ui::run_workspace_with_progressive_tracing(
        |request| commands(request, Arc::clone(&ui_stop), &mut |_| true),
        foreground,
        |request, cancel, publish| {
            let conditional = match request {
                WorkspaceRequest::Sessions(None) => false,
                WorkspaceRequest::SessionsIfChanged => true,
                _ => return Err("Roster worker received an unexpected request".into()),
            };
            let startup = open()?;
            if cancel.load(Ordering::Acquire) {
                return Err("Roster read cancelled".into());
            }
            let current_database = roster_refresh::database_stamp(&startup.db);
            if roster_store.is_none() || roster_database != current_database {
                roster_store = Some(
                    Store::open_read_only(&startup.db)
                        .map_err(|error| format!("Open roster history failed: {error}"))?,
                );
                roster_database = current_database;
                roster_revision = None;
            }
            roster_store
                .as_ref()
                .expect("roster history opened")
                .with_read_cancellation(Arc::clone(&cancel), |store| {
                    let notice = startup.notice();
                    let revision =
                        roster_refresh::Revision::read(store, &startup.db, notice.clone());
                    if conditional && roster_refresh::unchanged(&roster_revision, revision.as_ref())
                    {
                        #[cfg(any(target_os = "linux", target_os = "macos"))]
                        if attention::poll_workflow_delivery(store, &startup.db, &cancel).is_err() {
                            roster_revision = None;
                        } else {
                            return Ok(WorkspaceResponse::SessionsUnchanged);
                        }
                        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
                        return Ok(WorkspaceResponse::SessionsUnchanged);
                    }
                    let recent = if std::mem::take(&mut first_roster) {
                        let preview = store
                            .session_roster_preview(ROSTER_PAGE_SIZE)
                            .map_err(|error| format!("Read roster preview failed: {error}"))?;
                        if !preview.sessions.is_empty() {
                            let mut catalog = basic_session_catalog(store, &preview);
                            append_roster_notice(
                                &mut catalog,
                                "Loading run states and task details…".into(),
                            );
                            if !publish(bind_roster_file(
                                WorkspaceResponse::Sessions(catalog),
                                &startup.db,
                                roster_database,
                            )) || cancel.load(Ordering::Acquire)
                            {
                                return Err("Roster read cancelled".into());
                            }
                        }
                        store
                            .recent_sessions_during_catalog_build()
                            .map_err(|error| format!("Read recent sessions failed: {error}"))?
                    } else {
                        None
                    };
                    let loading_older = recent.is_some();
                    let page = match recent {
                        Some(page) => page,
                        None => query_roster_page(store, None)?,
                    };
                    let result = load_progressive_roster(
                        store,
                        &startup.db,
                        page,
                        || {
                            if loading_older {
                                Some("Showing recent sessions · loading older sessions…".into())
                            } else {
                                notice
                            }
                        },
                        || {
                            startup
                                .source_authority()
                                .or_else(|| native_session_context::configured_sources(&startup.db))
                        },
                        &cancel,
                        &mut |response| {
                            publish(bind_roster_file(response, &startup.db, roster_database))
                        },
                    );
                    // The recent subset still needs a full page even on an idle database.
                    if !loading_older && result.is_ok() && !cancel.load(Ordering::Acquire) {
                        roster_revision = revision.map(|revision| (revision, Instant::now()));
                    }
                    result.map(|response| bind_roster_file(response, &startup.db, roster_database))
                })
        },
        Arc::clone(&ui_stop),
        Some(Arc::clone(&roster_changed)),
        if db.is_some() {
            agenturm_ui::WorkspaceSource::Archive
        } else {
            agenturm_ui::WorkspaceSource::Live
        },
        agenturm_ui::WorkspaceControls {
            backfill: if db.is_none() {
                Some(Box::new(|cancel| {
                    startup
                        .get()
                        .and_then(|result| result.as_ref().ok())
                        .map_or_else(agenturm_kernel::BackfillProgress::default, |live| {
                            backfill::cockpit_status(&live.db, cancel)
                        })
                }))
            } else {
                None
            },
            tracing: (db.is_none()
                && std::io::IsTerminal::is_terminal(&std::io::stdin())
                && std::io::IsTerminal::is_terminal(&std::io::stdout()))
            .then(|| {
                Box::<tracing_setup::LocalSetup>::default()
                    as Box<dyn agenturm_ui::tracing_setup::Setup>
            }),
            decision_home: true,
        },
    )
    .map_err(|error| error.to_string())?;
    Ok(workspace_exit_code(exit))
}

pub(crate) fn workspace_exit_code(exit: agenturm_ui::WorkspaceExit) -> ExitCode {
    match exit {
        agenturm_ui::WorkspaceExit::Closed => ExitCode::SUCCESS,
        agenturm_ui::WorkspaceExit::Signal(signal) => {
            ExitCode::from(u8::try_from(128 + signal).unwrap_or(1))
        }
    }
}

pub fn execute_inspect_ui(options: &InspectOptions) -> Result<ExitCode, String> {
    execute_cockpit_with_extensions(Some(&options.db), options.extensions.clone())
}

fn install_process_extensions(
    app: &mut AgenturmApp,
    catalog: &ResolvedExtensionCatalog,
) -> Result<(), String> {
    for extension in &catalog.extensions {
        verify_extension_artifact(&extension.executable, &extension.sha256)?;
        let grants = extension
            .grants
            .iter()
            .map(|grant| match grant.as_str() {
                "usage" => Ok(ExtensionDataGrant::Usage),
                "message-role" => Ok(ExtensionDataGrant::MessageRole),
                "tool" => Ok(ExtensionDataGrant::Tool),
                "check" => Ok(ExtensionDataGrant::Check),
                "lifecycle" => Ok(ExtensionDataGrant::Lifecycle),
                "diagnostic" => Ok(ExtensionDataGrant::Diagnostic),
                _ => Err(format!(
                    "unsupported data grant for {}",
                    extension.plugin_id.as_str()
                )),
            })
            .collect::<Result<BTreeSet<_>, _>>()?;
        let process_extension =
            ProcessObservationExtension::new(ProcessObservationExtensionConfig {
                plugin_id: extension.plugin_id.clone(),
                executable: extension.executable.clone(),
                sha256: extension.sha256.clone(),
                features: extension.features.iter().cloned().collect(),
                grants,
            })?;
        app.register_observation_extension(extension.plugin_id.clone(), process_extension)
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn workspace_response(
    app: &mut AgenturmApp,
    store: &impl HistoryReader,
    db: &std::path::Path,
    request: WorkspaceRequest,
    notice: impl FnOnce() -> Option<String>,
    stop: &AtomicBool,
) -> Result<WorkspaceResponse, String> {
    workspace_response_with_sources(app, store, db, request, notice, None, &mut |_| true, stop)
}

#[allow(clippy::too_many_arguments)]
fn workspace_response_with_sources(
    app: &mut AgenturmApp,
    store: &impl HistoryReader,
    db: &std::path::Path,
    request: WorkspaceRequest,
    notice: impl FnOnce() -> Option<String>,
    native_sources: Option<&discovery::SourceAuthority>,
    publish: &mut dyn FnMut(WorkspaceResponse) -> bool,
    stop: &AtomicBool,
) -> Result<WorkspaceResponse, String> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let notification_unavailable = if matches!(
        &request,
        WorkspaceRequest::Sessions(None)
            | WorkspaceRequest::History {
                selection: HistorySelection::All(_),
                before: None,
                ..
            }
            | WorkspaceRequest::MetricHistory(_)
            | WorkspaceRequest::Work(
                agenturm_ui::WorkCommand::Workflow | agenturm_ui::WorkCommand::WorkflowAlerts
            )
    ) {
        attention::poll_workflow_delivery(store, db, stop).is_err()
    } else {
        false
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let notification_unavailable = {
        let _ = stop;
        false
    };
    match request {
        WorkspaceRequest::SessionsIfChanged => {
            Err("Roster probes require the roster reader".into())
        }
        WorkspaceRequest::Sessions(before) => {
            let mut catalog = if let Some(native_sources) = native_sources {
                load_session_catalog_with_sources(store, db, before, Some(native_sources))?
            } else {
                load_session_catalog(store, db, before)?
            };
            if notification_unavailable {
                let status = "Workflow notification check unavailable";
                catalog.notice = Some(
                    catalog
                        .notice
                        .map_or_else(|| status.into(), |prior| format!("{prior} · {status}")),
                );
            }
            catalog.notice = match (notice(), catalog.notice) {
                (Some(startup), Some(coverage)) if startup != coverage => {
                    Some(format!("{startup} · {coverage}"))
                }
                (startup, coverage) => startup.or(coverage),
            };
            Ok(WorkspaceResponse::Sessions(catalog))
        }
        WorkspaceRequest::MoreRequests(from) => more_requests(store, db, from, native_sources),
        WorkspaceRequest::Work(command) => {
            cockpit_workflows::execute(store, db, command, native_sources, stop)
                .map(WorkspaceResponse::Work)
        }
        WorkspaceRequest::MarkReviewed(session) => {
            cockpit_workflows::verify_review_snapshot(store, &session)?;
            let ledger = store.review_ledger(db, &session)?;
            let key = ReviewKey {
                harness_id: ExtensionId::parse(session.harness_id)
                    .map_err(|error| error.to_string())?,
                session_id: session.session_id,
            };
            let version = StoredReviewVersion {
                receipt_sequence: session.review_version.receipt_sequence,
                retained_observations: session.review_version.retained_observations,
                read_incarnation: session.snapshot_id.incarnation(),
            };
            let saved = ledger
                .mark_reviewed(&key, version, session.snapshot_id)
                .map_err(|error| format!("Save review failed: {error}"))?;
            if !saved
                && ledger
                    .reviewed_in(std::slice::from_ref(&key), version.read_incarnation)
                    .map_err(|error| format!("Read reviews failed: {error}"))?
                    .get(&key)
                    != Some(&version)
            {
                return Err(
                    "A newer review is already saved. Refresh to see current evidence.".into(),
                );
            }
            Ok(WorkspaceResponse::ReviewSaved)
        }
        WorkspaceRequest::EvidenceInbox => crate::evidence_inbox_page::build_inbox_state(store, db)
            .map(|state| WorkspaceResponse::EvidenceInbox(Box::new(state))),
        WorkspaceRequest::DecisionHome {
            saved,
            selected,
            filter,
        } => {
            let options = if saved {
                crate::decision_page::DecisionPageOptions::saved()
            } else {
                crate::decision_page::DecisionPageOptions::live()
            }
            .with_selected_owner(selected)
            .with_filter(filter);
            let page = crate::decision_loader::load_decision_progressively(
                store,
                db,
                &options,
                stop,
                &mut |summary| {
                    let input = crate::decision_page::decision_home_input(&summary);
                    let reviews = crate::decision_page::decision_reviews(&summary);
                    let selected_owner = summary.selected_owner();
                    let source_failed = !summary.source_failures.is_empty();
                    let sessions_loaded = summary.sessions_loaded;
                    let saved = summary.is_saved();
                    let notice = crate::decision_page::decision_home_notice(&summary);
                    publish(WorkspaceResponse::DecisionHome(Box::new(
                        agenturm_ui::DecisionHomePage {
                            input,
                            selected_owner,
                            health: None,
                            visits: None,
                            reviews,
                            notice,
                            sessions_loaded,
                            source_failed,
                            saved,
                            progressive: true,
                        },
                    )))
                },
            )
            .map_err(|failure| failure.message)?;
            let input = crate::decision_page::decision_home_input(&page);
            let reviews = crate::decision_page::decision_reviews(&page);
            let visits = crate::decision_page::decision_visit_state(&page, db);
            let selected_owner = page.selected_owner();
            let source_failed = !page.source_failures.is_empty();
            let sessions_loaded = page.sessions_loaded;
            let saved = page.is_saved();
            let health = Some(page.health.clone());
            let notice = if page.selected_owner_missing {
                Some("The selected run left this page; kept the nearest recorded row.".into())
            } else {
                crate::decision_page::decision_home_notice(&page)
            };
            Ok(WorkspaceResponse::DecisionHome(Box::new(
                agenturm_ui::DecisionHomePage {
                    input,
                    selected_owner,
                    health,
                    visits,
                    reviews,
                    notice,
                    sessions_loaded,
                    source_failed,
                    saved,
                    progressive: false,
                },
            )))
        }
        WorkspaceRequest::DecisionVisitAck { saved, request } => {
            let options = if saved {
                crate::decision_page::DecisionPageOptions::saved()
            } else {
                crate::decision_page::DecisionPageOptions::live()
            };
            let page = crate::decision_page::load_decision_page(store, db, &options, stop)
                .map_err(|failure| failure.message)?;
            crate::decision_page::decision_visit_ack(&page, db, &request)
                .map(|state| WorkspaceResponse::DecisionVisitState(Box::new(state)))
                .ok_or_else(|| "Review state is unavailable".into())
        }
        WorkspaceRequest::DecisionVisitUndo { saved, request } => {
            let options = if saved {
                crate::decision_page::DecisionPageOptions::saved()
            } else {
                crate::decision_page::DecisionPageOptions::live()
            };
            let page = crate::decision_page::load_decision_page(store, db, &options, stop)
                .map_err(|failure| failure.message)?;
            crate::decision_page::decision_visit_undo(&page, db, &request)
                .map(|state| WorkspaceResponse::DecisionVisitState(Box::new(state)))
                .ok_or_else(|| "Review state is unavailable".into())
        }
        WorkspaceRequest::ReviewVisibility(value) => Ok(WorkspaceResponse::ReviewVisibility(value)),
        WorkspaceRequest::MetricHistory(query) => store
            .query_metric_history(&query)
            .map(WorkspaceResponse::MetricHistory),
        WorkspaceRequest::History {
            selection,
            before,
            include_reviews,
        } => {
            let selected_agent_scope = matches!(&selection, HistorySelection::Session(_, _));
            let mut page = load_workspace_history_with_sources(
                app,
                store,
                db,
                selection,
                before,
                include_reviews,
                native_sources,
            )?;
            if page.features.permission_timeline.is_some() {
                return Ok(WorkspaceResponse::History(page));
            }
            page.history_identity = store.workspace_history_identity();
            page.private_telemetry_history = store.private_telemetry_history();
            if store.session_title_store().is_some() && !selected_agent_scope {
                let configured;
                let authority = if native_sources.is_some() {
                    native_sources
                } else {
                    configured = native_session_context::configured_sources(db);
                    configured.as_ref()
                };
                page.features.mcp_inventory = mcp_inventory::configured(authority);
            }
            Ok(WorkspaceResponse::History(page))
        }
    }
}

fn load_session_catalog(
    store: &impl HistoryReader,
    db: &std::path::Path,
    before: Option<SessionCursor>,
) -> Result<SessionCatalog, String> {
    load_session_catalog_with_sources(store, db, before, None)
}

/// Publish actionable rows before reading the slower, optional metadata. Both
/// stages use the same retained page: enrichment never reissues a latest query.
fn load_progressive_roster(
    store: &impl HistoryReader,
    db: &std::path::Path,
    mut page: agenturm_store::SessionPage,
    notice: impl FnOnce() -> Option<String>,
    sources: impl FnOnce() -> Option<discovery::SourceAuthority>,
    stop: &AtomicBool,
    publish: &mut dyn FnMut(WorkspaceResponse) -> bool,
) -> Result<WorkspaceResponse, String> {
    let mut catalog = basic_session_catalog(store, &page);
    if page.sessions.is_empty() {
        let sources = sources();
        enrich_session_catalog(store, db, &mut page, &mut catalog, true, sources.as_ref());
        if let Some(status) = notice() {
            append_roster_notice(&mut catalog, status);
        }
        return Ok(WorkspaceResponse::Sessions(catalog));
    }
    let mut initial = catalog.clone();
    append_roster_notice(
        &mut initial,
        "Loading task details and attention status…".into(),
    );
    if !publish(WorkspaceResponse::Sessions(initial)) || stop.load(Ordering::Acquire) {
        return Ok(WorkspaceResponse::Sessions(catalog));
    }
    let sources = sources();
    enrich_session_catalog(store, db, &mut page, &mut catalog, true, sources.as_ref());
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if !stop.load(Ordering::Acquire) && attention::poll_workflow_delivery(store, db, stop).is_err()
    {
        append_roster_notice(
            &mut catalog,
            "Workflow notification check unavailable".into(),
        );
    }
    if let Some(status) = notice() {
        append_roster_notice(&mut catalog, status);
    }
    Ok(WorkspaceResponse::Sessions(catalog))
}

fn append_roster_notice(catalog: &mut SessionCatalog, status: String) {
    catalog.notice = Some(match catalog.notice.take() {
        Some(previous) if previous != status => format!("{previous} · {status}"),
        _ => status,
    });
}

fn bind_roster_file(
    mut response: WorkspaceResponse,
    db: &std::path::Path,
    database: Option<roster_refresh::DatabaseStamp>,
) -> WorkspaceResponse {
    if let WorkspaceResponse::Sessions(catalog) = &mut response {
        let current = roster_refresh::database_stamp(db)
            .and_then(roster_refresh::DatabaseStamp::history_file_binding);
        catalog.local_history_file = database
            .and_then(roster_refresh::DatabaseStamp::history_file_binding)
            .filter(|opened| current == Some(*opened));
    }
    response
}

fn query_roster_page(
    store: &impl HistoryReader,
    before: Option<SessionCursor>,
) -> Result<agenturm_store::SessionPage, String> {
    let mut query = SessionQuery::latest(ROSTER_PAGE_SIZE);
    query.before = before.map(|cursor| SessionPosition {
        observed_at_unix_ns: cursor.updated_at_unix_ns,
        harness_id: cursor.harness_id,
        session_id: cursor.session_id,
        snapshot_id: cursor.snapshot_id,
    });
    query.snapshot_id = query.before.as_ref().map(|cursor| cursor.snapshot_id);
    store
        .query_roster_sessions(&query)
        .map_err(|error| format!("Read sessions failed: {error}"))
}

fn load_session_catalog_with_sources(
    store: &impl HistoryReader,
    db: &std::path::Path,
    before: Option<SessionCursor>,
    source_authority: Option<&discovery::SourceAuthority>,
) -> Result<SessionCatalog, String> {
    let pin_pending = before.is_none();
    let mut page = query_roster_page(store, before)?;
    let mut catalog = basic_session_catalog(store, &page);
    enrich_session_catalog(
        store,
        db,
        &mut page,
        &mut catalog,
        pin_pending,
        source_authority,
    );
    Ok(catalog)
}

fn basic_recorded_session(
    session: &agenturm_store::SessionSummary,
    snapshot_id: agenturm_kernel::ReadSnapshot,
    history_identity: Option<&str>,
) -> RecordedSession {
    let life = session.lifecycle.as_ref();
    RecordedSession {
        harness_id: session.harness_id.as_str().to_owned(),
        session_id: session.session_id.clone(),
        provider_display_name: None,
        project_origin: None,
        project_path: None,
        task_title: None,
        native_context: None,
        worker_id: native_session_context::page_worker_id(session),
        pending_requests: Vec::new(),
        history_identity: history_identity.map(str::to_owned),
        updated_at_unix_ns: session.observed_at_unix_ns,
        snapshot_id,
        state: life.map(|life| life.state.clone()),
        reason: life.and_then(|life| life.reason_code.clone()),
        turn_id: life.and_then(|life| life.turn_id.clone()),
        worker_failures: session
            .worker_lifecycles
            .iter()
            .filter(|life| agenturm_kernel::is_failure_outcome(&life.state))
            .filter_map(|life| {
                Some(WorkerOutcome {
                    worker_id: life.worker_id.clone()?,
                    turn_id: life.turn_id.clone(),
                    state: life.state.clone(),
                    reason: life.reason_code.clone(),
                })
            })
            .collect(),
        worker_failures_truncated: session.worker_lifecycles_truncated,
        parent_session_id: session.parent_session_id.clone(),
        relationship_kind: session.relationship_kind,
        review_version: ReviewVersion {
            receipt_sequence: session.review_version.receipt_sequence,
            retained_observations: session.review_version.retained_observations,
        },
        reviewed: false,
        review_status_known: false,
        pending_status_known: false,
        home_evidence: Default::default(),
    }
}

fn basic_session_catalog(
    store: &impl HistoryReader,
    page: &agenturm_store::SessionPage,
) -> SessionCatalog {
    let history_identity = store.workspace_history_identity();
    let sessions = page
        .sessions
        .iter()
        .map(|session| {
            basic_recorded_session(session, page.snapshot_id, history_identity.as_deref())
        })
        .collect();
    let older = page.next_before.as_ref().map(|cursor| SessionCursor {
        harness_id: cursor.harness_id.clone(),
        session_id: cursor.session_id.clone(),
        updated_at_unix_ns: cursor.observed_at_unix_ns,
        snapshot_id: cursor.snapshot_id,
    });
    SessionCatalog {
        sessions,
        local_history_file: None,
        older,
        request_continuation: None,
        notice: page
            .lifecycle_coverage_partial
            .then(|| PARTIAL_RUN_STATES.into()),
        local_day: local_day::current(),
    }
}

fn more_requests(
    store: &impl HistoryReader,
    db: &std::path::Path,
    from: agenturm_ui::RequestContinuation,
    source_authority: Option<&discovery::SourceAuthority>,
) -> Result<WorkspaceResponse, String> {
    let snapshot = from.proof.snapshot_id;
    let identity = &from.proof.history_identity;
    let page = cockpit_workflows::roster_pending_page(store, db, snapshot, Some(&from))?;
    let mut pending = std::collections::BTreeMap::<_, Vec<_>>::new();
    for item in page.items {
        pending
            .entry((item.owner.source.clone(), item.owner.session.clone()))
            .or_default()
            .push(item);
    }
    let count = pending.len();
    let mut rows = Vec::new();
    if count != 0 {
        let exact = store.query_roster_sessions(&SessionQuery {
            session_keys: Some(
                pending
                    .keys()
                    .map(|(source, session)| agenturm_store::SessionKey {
                        harness_id: source.clone(),
                        session_id: session.clone(),
                    })
                    .collect(),
            ),
            snapshot_id: Some(snapshot),
            ..SessionQuery::latest(count)
        })?;
        if exact.snapshot_id != snapshot || exact.next_before.is_some() {
            return Err("Pending session history changed; refresh Home".into());
        }
        let mut titles = session_titles::load(store, db, &exact);
        let mut projects = session_projects::load(store.session_title_store(), db, &exact);
        for session in exact.sessions {
            let key = (
                session.harness_id.as_str().to_owned(),
                session.session_id.clone(),
            );
            let Some(requests) = pending.remove(&key) else {
                return Err("Pending session scope changed; refresh Home".into());
            };
            let mut row = basic_recorded_session(&session, snapshot, identity.as_deref());
            let context_key = native_session_context::SessionKey::for_page_session(&session);
            row.task_title = titles.remove(&context_key).map(String::into_boxed_str);
            if let Some(project) = projects.remove(&context_key) {
                row.project_path = Some(project.into_boxed_str());
                row.project_origin = Some(ProjectOrigin::OperatorTaskWorkspace);
            }
            row.pending_requests = requests;
            row.pending_status_known = !page.partial;
            rows.push(row);
        }
    }
    if store.workspace_history_identity() != *identity
        || (store.session_title_store().is_some()
            && !Store::open_read_only(db).ok().is_some_and(|current| {
                current.workspace_history_identity() == *identity
                    && current.read_incarnation().ok() == Some(snapshot.incarnation())
            }))
    {
        return Err("Pending request history changed; refresh Home".into());
    }
    if let Some(authority) = source_authority {
        authority.label_sessions(&mut rows);
    }
    let partial = page.partial || !pending.is_empty();
    Ok(WorkspaceResponse::MoreRequests {
        from,
        rows,
        next: page.next,
        partial,
    })
}

fn enrich_session_catalog(
    store: &impl HistoryReader,
    db: &std::path::Path,
    page: &mut agenturm_store::SessionPage,
    catalog: &mut SessionCatalog,
    pin_pending: bool,
    source_authority: Option<&discovery::SourceAuthority>,
) {
    let mut pending = std::collections::HashMap::<_, Vec<_>>::new();
    let mut pending_status_known = false;
    match cockpit_workflows::roster_pending_page(store, db, page.snapshot_id, None) {
        Ok(cockpit_workflows::PendingRequestPage {
            items,
            partial,
            next,
        }) => {
            pending_status_known = !partial;
            if pin_pending {
                catalog.request_continuation = next;
            }
            if partial {
                append_roster_notice(catalog, "Pending request coverage is partial".into());
            }
            for item in items {
                pending
                    .entry((item.owner.source.clone(), item.owner.session.clone()))
                    .or_default()
                    .push(item);
            }
            if pin_pending {
                // Resolve exact source/session facts at the initial watermark.
                // The extra rows must not move the regular pagination cursor.
                let included = page
                    .sessions
                    .iter()
                    .map(|row| (row.harness_id.as_str(), row.session_id.as_str()))
                    .collect::<std::collections::HashSet<_>>();
                let keys = pending
                    .keys()
                    .filter(|(source, session)| {
                        !included.contains(&(source.as_str(), session.as_str()))
                    })
                    .map(|(source, session)| agenturm_store::SessionKey {
                        harness_id: source.clone(),
                        session_id: session.clone(),
                    })
                    .collect::<Vec<_>>();
                let count = keys.len();
                if count > 0 {
                    match store.query_roster_sessions(&SessionQuery {
                        session_keys: Some(keys),
                        snapshot_id: Some(page.snapshot_id),
                        ..SessionQuery::latest(count)
                    }) {
                        Ok(pinned) if pinned.snapshot_id == page.snapshot_id => {
                            if pinned.lifecycle_coverage_partial {
                                append_roster_notice(catalog, PARTIAL_RUN_STATES.into());
                            }
                            let history_identity = store.workspace_history_identity();
                            catalog.sessions.extend(pinned.sessions.iter().map(|row| {
                                basic_recorded_session(
                                    row,
                                    page.snapshot_id,
                                    history_identity.as_deref(),
                                )
                            }));
                            if pinned.sessions.len() != count {
                                append_roster_notice(
                                    catalog,
                                    "Pending session pinning is partial".into(),
                                );
                            }
                            page.sessions.extend(pinned.sessions);
                        }
                        _ => append_roster_notice(
                            catalog,
                            "Pending session pinning is unavailable".into(),
                        ),
                    }
                }
            }
        }
        Err(_) => append_roster_notice(catalog, "Pending request status unavailable".into()),
    }
    if page.sessions.is_empty() {
        return;
    }
    if let Some(authority) = source_authority {
        authority.label_sessions(&mut catalog.sessions);
    }
    let mut titles = session_titles::load(store, db, page);
    let mut activity = session_titles::roster_activity(store, page);
    let mut projects = session_projects::load(store.session_title_store(), db, page);
    let mut native =
        native_session_context::load(store.session_title_store(), db, page, source_authority);
    let keys = page
        .sessions
        .iter()
        .map(|session| ReviewKey {
            harness_id: session.harness_id.clone(),
            session_id: session.session_id.clone(),
        })
        .collect::<Vec<_>>();
    let reviewed = match ReviewLedger::open(db).and_then(|ledger| {
        // Pending requests can add pins after the regular 200-row page.
        // Keep every sidecar query within its usual page-size bound.
        let mut reviewed = std::collections::BTreeMap::new();
        for chunk in keys.chunks(agenturm_store::MAX_SESSION_PAGE_SIZE) {
            reviewed.extend(ledger.reviewed_in(chunk, page.snapshot_id.incarnation())?);
        }
        Ok(reviewed)
    }) {
        Ok(reviewed) => Some(reviewed),
        Err(error) => {
            let _ = &error;
            append_roster_notice(catalog, "Review status unavailable".into());
            None
        }
    };
    let incomplete_names = native.values().filter(|row| row.partial_title).count();
    if incomplete_names > 0 {
        append_roster_notice(
            catalog,
            format!(
                "Native title coverage is partial · {incomplete_names} source(s) have only verified header metadata within the scan budget"
            ),
        );
    }
    let mut remaining_owner_reads = session_titles::UNNAMED_OWNER_LIMIT;
    for ((row, session), key) in catalog.sessions.iter_mut().zip(&page.sessions).zip(keys) {
        let session_key = native_session_context::SessionKey::for_page_session(session);
        let metadata = native.remove(&session_key);
        if let Some(native_at) = metadata
            .as_ref()
            .and_then(|row| row.native_updated_at_unix_ns)
        {
            // Recency is the native source clock, not how far the collector
            // has backfilled. A running session stays visibly current while
            // its transcript backlog is still being ingested.
            row.updated_at_unix_ns = row.updated_at_unix_ns.max(native_at);
        }
        // Verified precedence: operator saved task title, then verified native
        // explicit title, then the separately marked opt-in inferred fallback.
        let task_title = titles
            .remove(&session_key)
            .or_else(|| metadata.as_ref().and_then(|row| row.title.clone()))
            .or_else(|| metadata.as_ref().and_then(|row| row.inferred_title.clone()))
            .map(String::into_boxed_str);
        let project = projects
            .remove(&session_key)
            .map(|path| (path, ProjectOrigin::OperatorTaskWorkspace))
            .or_else(|| {
                metadata
                    .as_ref()
                    .and_then(|row| row.workspace.clone())
                    .map(|path| (path, ProjectOrigin::NativeRecordedWorkspace))
            });
        let (project_path, project_origin) = project.map_or((None, None), |(path, origin)| {
            (Some(path.into_boxed_str()), Some(origin))
        });
        let last_activity = activity
            .captions
            .remove(&session_key)
            .or_else(|| {
                let local = store.session_title_store()?;
                if remaining_owner_reads == 0
                    || task_title.is_some()
                    || metadata.as_ref().is_some_and(|m| m.agent_name.is_some())
                {
                    return None;
                }
                remaining_owner_reads -= 1;
                session_titles::owner_caption(
                    local,
                    page.snapshot_id,
                    &session_key,
                    row.worker_id.as_deref(),
                )
            })
            .map(String::into_boxed_str);
        let recent_permission = activity.permission.remove(&session_key);
        let has_native_fields = metadata.as_ref().is_some_and(|metadata| {
            metadata.agent_name.is_some()
                || metadata.agent_role.is_some()
                || metadata.agent_path.is_some()
                || metadata.model_provider.is_some()
        });
        let native_context =
            if has_native_fields || last_activity.is_some() || recent_permission.is_some() {
                let metadata = metadata.unwrap_or_default();
                Some(Box::new(NativeSessionContext {
                    agent_name: metadata.agent_name.map(String::into_boxed_str),
                    agent_role: metadata.agent_role.map(String::into_boxed_str),
                    agent_path: metadata.agent_path.map(String::into_boxed_str),
                    model_provider: metadata.model_provider.map(String::into_boxed_str),
                    last_activity,
                    recent_permission,
                }))
            } else {
                None
            };
        row.project_origin = project_origin;
        row.project_path = project_path;
        row.task_title = task_title;
        row.native_context = native_context;
        row.pending_requests = pending
            .remove(&(row.harness_id.clone(), row.session_id.clone()))
            .unwrap_or_default();
        row.pending_status_known = pending_status_known;
        row.review_status_known = reviewed.is_some();
        row.reviewed =
            reviewed.as_ref().and_then(|rows| rows.get(&key)) == Some(&session.review_version);
        row.home_evidence = activity.home_evidence(
            &session_key,
            session,
            page.snapshot_id,
            &catalog.local_day,
            row.review_status_known && !row.reviewed,
        );
    }
}

fn default_finding_capture_access(allows_private_capture: bool) -> findings::FindingCaptureAccess {
    if allows_private_capture {
        findings::FindingCaptureAccess::Allowed
    } else {
        findings::FindingCaptureAccess::Unavailable
    }
}

trait HistoryReader: ObservationStore {
    /// Optional bounded current-revision read. Older readers still expose
    /// review records as history, without asserting a current verdict.
    fn query_review_history(
        &self,
        _query: &ObservationQuery,
        _turn: Option<&str>,
        _worker: Option<Option<&str>>,
    ) -> Result<Option<agenturm_kernel::ObservationPage>, String> {
        Ok(None)
    }

    fn query_pending_requests(
        &self,
        _query: &agenturm_store::request_index_page::RequestQuery,
    ) -> Result<Option<agenturm_store::request_index_page::RequestPage>, String> {
        Ok(None)
    }
    /// Bounded indexed lifecycle summary for the decision Home summary page.
    /// Readers backed by a local `Store` reuse its optimized summary query;
    /// other readers return `None` and callers keep summary rows pending.
    fn query_decision_summary(
        &self,
        query: &agenturm_store::decision_summary::DecisionSummaryQuery,
    ) -> Result<Option<agenturm_store::decision_summary::DecisionSummaryPage>, String> {
        match self.session_title_store() {
            Some(store) => store
                .query_decision_summary(query)
                .map_err(|error| error.to_string()),
            None => Ok(None),
        }
    }
    /// Optional batched decision observation window. Default readers return
    /// `None`, preserving their existing bounded per-session read and failure
    /// isolation path.
    fn query_decision_observation_window(
        &self,
        _query: &agenturm_store::decision_summary::DecisionWindowQuery,
    ) -> Result<Option<agenturm_store::decision_summary::DecisionWindowPage>, String> {
        Ok(None)
    }
    fn review_ledger(
        &self,
        marker: &std::path::Path,
        _session: &agenturm_ui::RecordedSession,
    ) -> Result<ReviewLedger, String> {
        ReviewLedger::open(marker).map_err(|error| format!("Open reviews failed: {error}"))
    }
    fn query_selected_evals(
        &self,
        source: &ExtensionId,
        query: &agenturm_store::SelectedEvalQuery,
    ) -> Result<Option<agenturm_store::SelectedEvalPage>, String>;
    fn allows_private_capture(&self) -> bool {
        cfg!(any(target_os = "linux", target_os = "macos"))
    }
    fn finding_capture_access(&self) -> findings::FindingCaptureAccess {
        default_finding_capture_access(self.allows_private_capture())
    }
    fn private_telemetry_history(&self) -> Option<String> {
        None
    }
    fn workspace_history_identity(&self) -> Option<String> {
        self.private_telemetry_history()
    }

    fn local_host_data(&self) -> bool {
        true
    }
    fn query_host_inventory(&self) -> Result<agenturm_kernel::ObservationPage, String> {
        Err("Recorded Host inventory is unavailable from this reader".into())
    }

    fn query_host_history(
        &self,
        _: &ObservationQuery,
    ) -> Result<agenturm_kernel::ObservationPage, String> {
        Err("Host history is unavailable from this receiver".into())
    }
    fn workspace_ledger(
        &self,
        marker: &std::path::Path,
    ) -> Result<agenturm_store::WorkspaceLedger, String>;
    fn session_title_store(&self) -> Option<&Store> {
        None
    }
    fn query_execution_clocks(
        &self,
        query: &agenturm_store::native_attention::ExecutionClockQuery,
    ) -> Result<agenturm_store::native_attention::ExecutionClockPage, String>;
    fn query_native_attention(
        &self,
        query: &agenturm_store::native_attention::NativeAttentionQuery,
    ) -> Result<agenturm_store::native_attention::NativeAttentionPage, String>;
    fn query_standalone_trace(
        &self,
        query: &agenturm_store::StandaloneTraceQuery,
    ) -> Result<agenturm_kernel::ObservationPage, String>;
    fn query_projected_history(
        &self,
        query: &ObservationQuery,
        projection: &agenturm_kernel::retained_history::HistoryProjection,
        turn: Option<&str>,
        worker: Option<Option<&str>>,
    ) -> Result<agenturm_kernel::ObservationPage, String>;
    fn query_mcp_traces(
        &self,
        query: &agenturm_store::McpTraceQuery,
    ) -> Result<Option<agenturm_kernel::ObservationPage>, String>;
    fn query_metric_history(
        &self,
        query: &agenturm_kernel::retained_history::MetricHistoryQuery,
    ) -> Result<agenturm_kernel::retained_history::MetricHistoryPage, String>;
    fn query_usage_history(
        &self,
        query: &agenturm_kernel::retained_history::UsageHistoryQuery,
    ) -> Result<agenturm_kernel::retained_history::UsageHistoryPage, String>;
    fn query_sessions(&self, query: &SessionQuery) -> Result<agenturm_store::SessionPage, String>;
    fn query_roster_sessions(
        &self,
        query: &SessionQuery,
    ) -> Result<agenturm_store::SessionPage, String> {
        self.query_sessions(query)
    }
    /// Bounded catalog preview without lifecycle/relationship fact lookups.
    /// `None` means the reader or store cannot serve the preview and callers
    /// must use the full roster path.
    fn query_decision_roster_preview(
        &self,
        _limit: usize,
    ) -> Result<Option<agenturm_store::SessionPage>, String> {
        Ok(None)
    }
    fn query_linked_traces(
        &self,
        query: &ObservationQuery,
    ) -> Result<agenturm_kernel::ObservationPage, String>;
    fn query_linked_turn_traces(
        &self,
        query: &ObservationQuery,
        turn_id: &str,
        worker_id: Option<&str>,
    ) -> Result<agenturm_kernel::ObservationPage, String>;
    fn review_trace_turn(
        &self,
        query: &TraceReviewQuery,
    ) -> Result<Option<ResolvedTraceReview>, String>;
}

impl HistoryReader for Store {
    fn query_review_history(
        &self,
        query: &ObservationQuery,
        turn: Option<&str>,
        worker: Option<Option<&str>>,
    ) -> Result<Option<agenturm_kernel::ObservationPage>, String> {
        Store::query_review_history(self, query, turn, worker)
            .map_err(|error| format!("History unavailable · {error}"))
    }

    fn query_pending_requests(
        &self,
        query: &agenturm_store::request_index_page::RequestQuery,
    ) -> Result<Option<agenturm_store::request_index_page::RequestPage>, String> {
        Store::query_pending_requests(self, query, None).map_err(|error| error.to_string())
    }
    fn query_decision_summary(
        &self,
        query: &agenturm_store::decision_summary::DecisionSummaryQuery,
    ) -> Result<Option<agenturm_store::decision_summary::DecisionSummaryPage>, String> {
        Store::query_decision_summary(self, query).map_err(|error| error.to_string())
    }
    fn query_decision_observation_window(
        &self,
        query: &agenturm_store::decision_summary::DecisionWindowQuery,
    ) -> Result<Option<agenturm_store::decision_summary::DecisionWindowPage>, String> {
        Store::query_decision_observation_window(self, query).map_err(|error| error.to_string())
    }
    fn review_ledger(
        &self,
        path: &std::path::Path,
        session: &agenturm_ui::RecordedSession,
    ) -> Result<ReviewLedger, String> {
        let identity = session
            .history_identity
            .as_deref()
            .ok_or("The selected Review has no established history identity")?;
        ReviewLedger::open_for_history(path, identity, session.snapshot_id)
            .map_err(|error| format!("Open reviews failed: {error}"))
    }
    fn workspace_history_identity(&self) -> Option<String> {
        Store::history_identity(self).ok()
    }
    fn session_title_store(&self) -> Option<&Store> {
        Some(self)
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn private_telemetry_history(&self) -> Option<String> {
        self.history_identity().ok()
    }
    fn query_selected_evals(
        &self,
        source: &ExtensionId,
        query: &agenturm_store::SelectedEvalQuery,
    ) -> Result<Option<agenturm_store::SelectedEvalPage>, String> {
        self.query_selected_eval_outcomes(source, query)
            .map_err(|error| error.to_string())
    }
    fn query_host_history(
        &self,
        query: &ObservationQuery,
    ) -> Result<agenturm_kernel::ObservationPage, String> {
        Store::query_host_history(self, query, None).map_err(|error| error.to_string())
    }
    fn workspace_ledger(
        &self,
        marker: &std::path::Path,
    ) -> Result<agenturm_store::WorkspaceLedger, String> {
        agenturm_store::WorkspaceLedger::open(marker).map_err(|error| error.to_string())
    }
    fn query_execution_clocks(
        &self,
        query: &agenturm_store::native_attention::ExecutionClockQuery,
    ) -> Result<agenturm_store::native_attention::ExecutionClockPage, String> {
        Store::query_execution_clocks(self, query, None).map_err(|error| error.to_string())
    }
    fn query_native_attention(
        &self,
        query: &agenturm_store::native_attention::NativeAttentionQuery,
    ) -> Result<agenturm_store::native_attention::NativeAttentionPage, String> {
        Store::query_native_attention(self, query, None).map_err(|error| error.to_string())
    }
    fn query_standalone_trace(
        &self,
        query: &agenturm_store::StandaloneTraceQuery,
    ) -> Result<agenturm_kernel::ObservationPage, String> {
        Store::query_standalone_trace(self, query, None).map_err(|error| error.to_string())
    }
    fn query_projected_history(
        &self,
        query: &ObservationQuery,
        projection: &agenturm_kernel::retained_history::HistoryProjection,
        turn: Option<&str>,
        worker: Option<Option<&str>>,
    ) -> Result<agenturm_kernel::ObservationPage, String> {
        Store::query_projected_history(self, query, projection, turn, worker, None)
            .map_err(|error| error.to_string())
    }
    fn query_mcp_traces(
        &self,
        query: &agenturm_store::McpTraceQuery,
    ) -> Result<Option<agenturm_kernel::ObservationPage>, String> {
        Store::query_mcp_traces(self, query, None).map_err(|error| error.to_string())
    }
    fn query_metric_history(
        &self,
        query: &agenturm_kernel::retained_history::MetricHistoryQuery,
    ) -> Result<agenturm_kernel::retained_history::MetricHistoryPage, String> {
        Store::query_metric_history(self, query, None).map_err(|error| error.to_string())
    }
    fn query_usage_history(
        &self,
        query: &agenturm_kernel::retained_history::UsageHistoryQuery,
    ) -> Result<agenturm_kernel::retained_history::UsageHistoryPage, String> {
        Store::query_usage_history(self, query, None).map_err(|error| error.to_string())
    }
    fn query_sessions(&self, query: &SessionQuery) -> Result<agenturm_store::SessionPage, String> {
        Store::query_sessions(self, query).map_err(|error| error.to_string())
    }
    fn query_roster_sessions(
        &self,
        query: &SessionQuery,
    ) -> Result<agenturm_store::SessionPage, String> {
        Store::query_roster_sessions(self, query).map_err(|error| error.to_string())
    }
    fn query_decision_roster_preview(
        &self,
        limit: usize,
    ) -> Result<Option<agenturm_store::SessionPage>, String> {
        Store::decision_roster_preview(self, limit)
            .map(|page| {
                (page.snapshot_id.watermark() != 0 || !page.sessions.is_empty()).then_some(page)
            })
            .map_err(|error| error.to_string())
    }
    fn query_linked_traces(
        &self,
        query: &ObservationQuery,
    ) -> Result<agenturm_kernel::ObservationPage, String> {
        Store::query_linked_traces(self, query).map_err(|error| error.to_string())
    }
    fn query_linked_turn_traces(
        &self,
        query: &ObservationQuery,
        turn_id: &str,
        worker_id: Option<&str>,
    ) -> Result<agenturm_kernel::ObservationPage, String> {
        Store::query_linked_turn_traces(self, query, turn_id, worker_id)
            .map_err(|error| error.to_string())
    }
    fn review_trace_turn(
        &self,
        query: &TraceReviewQuery,
    ) -> Result<Option<ResolvedTraceReview>, String> {
        Store::review_trace_turn(self, query, None).map_err(|error| error.to_string())
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl HistoryReader for agenturm_storage_service::NativeStore {
    fn query_pending_requests(
        &self,
        query: &agenturm_store::request_index_page::RequestQuery,
    ) -> Result<Option<agenturm_store::request_index_page::RequestPage>, String> {
        use agenturm_storage_service::{ReaderHistoryReply, ReaderHistoryRequest};
        match self
            .reader_history(ReaderHistoryRequest::PendingRequests {
                query: query.clone(),
            })
            .map_err(|error| error.to_string())?
        {
            ReaderHistoryReply::PendingRequests(page) => Ok(page),
            _ => Err("Native reader returned an unexpected request page".into()),
        }
    }
    fn private_telemetry_history(&self) -> Option<String> {
        self.read_binding()
            .and_then(agenturm_storage_service::logical_read_identity)
            .map(str::to_owned)
    }
    fn query_selected_evals(
        &self,
        source: &ExtensionId,
        query: &agenturm_store::SelectedEvalQuery,
    ) -> Result<Option<agenturm_store::SelectedEvalPage>, String> {
        self.query_selected_eval_outcomes(source, query)
            .map_err(|error| error.to_string())
    }
    fn local_host_data(&self) -> bool {
        false
    }
    fn query_host_inventory(&self) -> Result<agenturm_kernel::ObservationPage, String> {
        self.query_host_inventory(None)
            .map_err(|error| error.to_string())
    }

    fn query_host_history(
        &self,
        query: &ObservationQuery,
    ) -> Result<agenturm_kernel::ObservationPage, String> {
        self.query_host_history(query)
            .map_err(|error| error.to_string())
    }
    fn workspace_ledger(
        &self,
        marker: &std::path::Path,
    ) -> Result<agenturm_store::WorkspaceLedger, String> {
        agenturm_store::WorkspaceLedger::open_with_history(marker, self.clone())
            .map_err(|error| error.to_string())
    }
    fn query_execution_clocks(
        &self,
        query: &agenturm_store::native_attention::ExecutionClockQuery,
    ) -> Result<agenturm_store::native_attention::ExecutionClockPage, String> {
        self.query_execution_clocks(query)
            .map_err(|error| error.to_string())
    }
    fn query_native_attention(
        &self,
        query: &agenturm_store::native_attention::NativeAttentionQuery,
    ) -> Result<agenturm_store::native_attention::NativeAttentionPage, String> {
        self.query_native_attention(query)
            .map_err(|error| error.to_string())
    }
    fn query_standalone_trace(
        &self,
        query: &agenturm_store::StandaloneTraceQuery,
    ) -> Result<agenturm_kernel::ObservationPage, String> {
        self.query_standalone_trace(query)
            .map_err(|error| error.to_string())
    }
    fn query_projected_history(
        &self,
        query: &ObservationQuery,
        projection: &agenturm_kernel::retained_history::HistoryProjection,
        turn: Option<&str>,
        worker: Option<Option<&str>>,
    ) -> Result<agenturm_kernel::ObservationPage, String> {
        self.query_projected_history(query, projection, turn, worker)
            .map_err(|error| error.to_string())
    }
    fn query_mcp_traces(
        &self,
        query: &agenturm_store::McpTraceQuery,
    ) -> Result<Option<agenturm_kernel::ObservationPage>, String> {
        self.query_mcp_traces(query)
            .map_err(|error| error.to_string())
    }
    fn query_metric_history(
        &self,
        query: &agenturm_kernel::retained_history::MetricHistoryQuery,
    ) -> Result<agenturm_kernel::retained_history::MetricHistoryPage, String> {
        self.query_metric_history(query)
            .map_err(|error| error.to_string())
    }
    fn query_usage_history(
        &self,
        query: &agenturm_kernel::retained_history::UsageHistoryQuery,
    ) -> Result<agenturm_kernel::retained_history::UsageHistoryPage, String> {
        self.query_usage_history(query)
            .map_err(|error| error.to_string())
    }
    fn query_sessions(&self, query: &SessionQuery) -> Result<agenturm_store::SessionPage, String> {
        self.query_sessions(query)
            .map_err(|error| error.to_string())
    }
    fn query_linked_traces(
        &self,
        query: &ObservationQuery,
    ) -> Result<agenturm_kernel::ObservationPage, String> {
        self.query_linked_traces(query)
            .map_err(|error| error.to_string())
    }
    fn query_linked_turn_traces(
        &self,
        query: &ObservationQuery,
        turn_id: &str,
        worker_id: Option<&str>,
    ) -> Result<agenturm_kernel::ObservationPage, String> {
        self.query_linked_turn_traces(query, turn_id, worker_id)
            .map_err(|error| error.to_string())
    }
    fn review_trace_turn(
        &self,
        query: &TraceReviewQuery,
    ) -> Result<Option<ResolvedTraceReview>, String> {
        self.review_trace_turn(query)
            .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
fn load_workspace_history(
    app: &mut AgenturmApp,
    store: &impl HistoryReader,
    db: &std::path::Path,
    selection: HistorySelection,
    before: Option<ObservationPosition>,
    include_reviews: bool,
) -> Result<agenturm_ui::HistoryPage, String> {
    load_workspace_history_with_sources(app, store, db, selection, before, include_reviews, None)
}

fn load_workspace_history_with_sources(
    app: &mut AgenturmApp,
    store: &impl HistoryReader,
    db: &std::path::Path,
    selection: HistorySelection,
    before: Option<ObservationPosition>,
    include_reviews: bool,
    native_sources: Option<&discovery::SourceAuthority>,
) -> Result<agenturm_ui::HistoryPage, String> {
    let (source, session, pinned) = match &selection {
        HistorySelection::PermissionTimeline(_)
        | HistorySelection::PermissionEvent(_)
        | HistorySelection::All(_) => (None, None, None),
        HistorySelection::McpSearch {
            scope, snapshot_id, ..
        } => {
            let (source, session) = match scope {
                McpSearchScope::All => (None, None),
                McpSearchScope::Session(row) => {
                    (Some(row.harness_id.as_str()), Some(&row.session_id))
                }
                McpSearchScope::Turn(row) => (Some(row.harness_id.as_str()), Some(&row.session_id)),
            };
            (source, session, Some(*snapshot_id))
        }
        HistorySelection::McpTraces {
            source_id,
            snapshot_id,
            ..
        } => (Some(source_id.as_str()), None, Some(*snapshot_id)),
        HistorySelection::Session(session, _) => (
            Some(session.harness_id.as_str()),
            Some(&session.session_id),
            Some(session.snapshot_id),
        ),
        HistorySelection::ReviewEdits(session) => (
            Some(session.harness_id.as_str()),
            Some(&session.session_id),
            Some(session.snapshot_id),
        ),
        HistorySelection::Turn(turn) => (
            Some(turn.harness_id.as_str()),
            Some(&turn.session_id),
            Some(turn.snapshot_id),
        ),
        HistorySelection::TurnReview(turn) => (
            Some(turn.harness_id.as_str()),
            Some(&turn.session_id),
            Some(turn.snapshot_id),
        ),
    };
    let query = ObservationQuery {
        harness_id: source.map(str::to_owned),
        session_id: session.cloned(),
        snapshot_id: before.as_ref().map(|cursor| cursor.snapshot_id).or(pinned),
        before,
        limit: INSPECT_PAGE_SIZE,
    };
    match selection {
        // Permission routes own their watermark; a generic history cursor
        // cannot override the opening proof or the exact event's snapshot.
        HistorySelection::PermissionTimeline(route) => {
            permission_history::timeline(store, db, &route)
        }
        HistorySelection::PermissionEvent(reference) => {
            permission_history::event(store, db, &reference)
        }
        HistorySelection::Session(session, SessionView::Permissions) => {
            permission_history::timeline(
                store,
                db,
                &agenturm_ui::PermissionRoute {
                    owner: agenturm_ui::WorkAnchor::from(&session),
                    request: None,
                    proof: agenturm_ui::RequestProof {
                        snapshot_id: session.snapshot_id,
                        history_identity: session.history_identity.clone(),
                    },
                    live: false,
                },
            )
        }
        HistorySelection::ReviewEdits(session) => {
            inspector_activity::review_edits(store, &session, query)
        }
        HistorySelection::McpSearch {
            scope,
            query: search,
            ..
        } => {
            let (turn, worker) = match &scope {
                McpSearchScope::Turn(row) => {
                    (Some(row.turn_id.as_str()), Some(row.worker_id.as_deref()))
                }
                _ => (None, None),
            };
            let retained = store.query_projected_history(
                &query,
                &agenturm_kernel::retained_history::HistoryProjection::Mcp {
                    query: Some(search),
                },
                turn,
                worker,
            )?;
            let continuation = retained.older_position();
            let mut snapshot = Snapshot {
                observations: retained.observations,
                observations_truncated: retained.has_more,
                history_snapshot_id: retained.snapshot_id,
                ..Snapshot::default()
            };
            let providers = session_evidence::workspace_provider_labels(&snapshot, native_sources);
            let ids =
                session_evidence::add_workspace_panes_with_providers(&mut snapshot, &providers);
            let mut page = inspector_activity::overview_page(snapshot);
            page.features.continuation = continuation.map(Box::new);
            page.operation_tables = ids.tables;
            page.evidence_tables = ids.evidence;
            page.initial_pane = Some(ids.mcp);
            Ok(page)
        }
        HistorySelection::McpTraces {
            source_id,
            event_id,
            revision,
            snapshot_id,
        } => {
            let page = store
                .query_mcp_traces(&agenturm_store::McpTraceQuery {
                    source_id,
                    event_id,
                    revision,
                    snapshot_id,
                    limit: INSPECT_PAGE_SIZE,
                    before: query.before,
                })?
                .ok_or("Selected MCP call is unavailable at this history snapshot")?;
            let mut snapshot = Snapshot {
                observations: page.observations,
                observations_truncated: page.has_more,
                history_snapshot_id: page.snapshot_id,
                ..Snapshot::default()
            };
            let providers = session_evidence::workspace_provider_labels(&snapshot, native_sources);
            let mut ids =
                session_evidence::add_workspace_panes_with_providers(&mut snapshot, &providers);
            let mut page = inspector_activity::overview_page(snapshot);
            page.initial_pane = Some(ids.traces);
            page.evidence_tables = std::mem::take(&mut ids.evidence);
            Ok(page)
        }
        HistorySelection::Turn(turn) => {
            let snapshot = app.kernel.refresh_worker_turn_with_store(
                store,
                query,
                &turn.turn_id,
                turn.worker_id.as_deref(),
            );
            let task = session_titles::review_title(store, db, &turn);
            let runtime = session_evidence::provider_label(
                &turn.harness_id,
                native_sources.and_then(|sources| sources.provider_display_name(&turn.harness_id)),
            );
            let owner = task.clone().unwrap_or_else(|| {
                format!(
                    "{runtime} {}",
                    if turn.worker_id.is_some() {
                        "worker"
                    } else {
                        "session"
                    }
                )
            });
            Ok(inspector_activity::turn_page_with_owner(
                snapshot,
                &turn,
                task.as_deref(),
                &owner,
                &runtime,
            ))
        }
        HistorySelection::TurnReview(turn) => {
            let older_page = query.before.is_some();
            let current = store.query_review_history(
                &query,
                Some(&turn.turn_id),
                Some(turn.worker_id.as_deref()),
            )?;
            let current_revisions = current.is_some();
            let snapshot = if let Some(page) = current {
                review_snapshot(page)
            } else {
                workspace_history_snapshot(app.kernel.refresh_worker_turn_with_store(
                    store,
                    query,
                    &turn.turn_id,
                    turn.worker_id.as_deref(),
                ))?
            };
            let coverage = session_evidence::turn_review::Coverage::for_page(
                current_revisions,
                snapshot.observations_truncated || older_page,
            );
            let task = session_titles::review_title(store, db, &turn);
            let runtime = session_evidence::provider_label(
                &turn.harness_id,
                native_sources.and_then(|sources| sources.provider_display_name(&turn.harness_id)),
            );
            Ok(inspector_activity::turn_review_page(
                snapshot,
                &turn,
                task.as_deref(),
                &runtime,
                store.allows_private_capture(),
                coverage,
            ))
        }
        HistorySelection::Session(mut session, view) => {
            if session.provider_display_name.is_none()
                && let Some(name) = native_sources
                    .and_then(|sources| sources.provider_display_name(&session.harness_id))
            {
                session.provider_display_name = Some(name.into());
            }
            if view == SessionView::Traces {
                let page = if session.harness_id.starts_with("otlp.") {
                    store.query_observations(&query)
                } else {
                    store.query_linked_traces(&query)
                }
                .map_err(|error| format!("Read session traces failed: {error}"))?;
                let mut snapshot = Snapshot {
                    observations: page.observations,
                    observations_truncated: page.has_more,
                    history_snapshot_id: page.snapshot_id,
                    ..Snapshot::default()
                };
                let (pane, evidence) =
                    session_evidence::add_session_trace_pane_for_session(&mut snapshot, &session);
                let mut page = inspector_activity::overview_page(snapshot);
                if !evidence.rows.is_empty() {
                    page.evidence_tables.insert(pane.clone(), evidence);
                }
                page.initial_pane = Some(pane);
                return Ok(page);
            }
            // The work log swaps in a projection-filtered page below, so
            // telemetry cannot crowd retained work out of the bound. Kept
            // beside the unfiltered page: Overview/Details/Tools panes on
            // this shared inspector page still see the full evidence.
            let work_query = (view == SessionView::Activity && session.worker_id.is_none())
                .then(|| query.clone());
            let older_page = query.before.is_some();
            let current_review = if view == SessionView::Review {
                store.query_review_history(&query, None, session.worker_id.as_deref().map(Some))?
            } else {
                None
            };
            let current_revisions = current_review.is_some();
            let history = if let Some(page) = current_review {
                review_snapshot(page)
            } else if view == SessionView::Mcp {
                // Apply the call projection before the page limit, otherwise a
                // busy session can hide every MCP call behind newer events.
                let retained = store.query_projected_history(
                    &query,
                    &agenturm_kernel::retained_history::HistoryProjection::Mcp { query: None },
                    None,
                    session.worker_id.as_deref().map(Some),
                )?;
                Snapshot {
                    observations: retained.observations,
                    observations_truncated: retained.has_more,
                    history_snapshot_id: retained.snapshot_id,
                    ..Snapshot::default()
                }
            } else {
                match session.worker_id.as_deref() {
                    Some(worker_id) => {
                        app.kernel
                            .refresh_worker_history_with_store(store, query, Some(worker_id))
                    }
                    None => app.refresh_history_query(store, query),
                }
            };
            let (mut snapshot, continuation) = visible_workspace_history(history, include_reviews)?;
            let coverage = session_evidence::turn_review::Coverage::for_page(
                current_revisions,
                snapshot.observations_truncated || older_page,
            );
            let mut panes = session_evidence::add_session_panes_for_view(
                &mut snapshot,
                &session,
                Some(view),
                coverage,
            );
            if view == SessionView::Changes {
                // Changes uses its own pane only; no shared inspector panes
                // or session-level overview/detail summaries are displayed.
                let mut page = inspector_activity::overview_page(snapshot);
                page.features.continuation = continuation.map(Box::new);
                page.operation_details = std::mem::take(&mut panes.change_targets);
                page.evidence_tables = std::mem::take(&mut panes.evidence);
                page.initial_pane = panes.changes;
                return Ok(page);
            }
            let mut overview_action = session_display::add_context_and_action_for_view(
                &mut snapshot,
                &panes.overview,
                &session,
                matches!(
                    view,
                    SessionView::Overview
                        | SessionView::Details
                        | SessionView::Activity
                        | SessionView::Tools
                ),
            )
            .map(overview_action_from_brief);
            if overview_action.as_ref().is_some_and(|action| {
                !panes
                    .evidence
                    .values()
                    .filter(|table| table.is_work_log())
                    .any(|table| {
                        table.work_log.iter().any(|entry| {
                            agenturm_ui::work_log_target_match_rank(entry, &action.target).is_some()
                        })
                    })
            }) {
                overview_action = None;
                if let Some(pane) = snapshot.panes.get_mut(&panes.overview) {
                    pane.rows.retain(|row| row.label != "Action");
                }
            }
            let references =
                session_display::summarize_details(&mut snapshot, &panes.details, &session);
            let mut page = inspector_activity::overview_page(snapshot);
            page.features.session_references = references;
            page.features.overview_action = (view == SessionView::Overview)
                .then_some(overview_action)
                .flatten();
            page.features.continuation = continuation.map(Box::new);
            if !page.snapshot.observations.is_empty() {
                page.review_pane = panes.review.clone();
            }
            page.operation_tables = std::mem::take(&mut panes.tables);
            page.evidence_tables = std::mem::take(&mut panes.evidence);
            if view == SessionView::Changes {
                page.operation_details = std::mem::take(&mut panes.change_targets);
            }
            if view == SessionView::Activity
                && let Some(work_query) = &work_query
                && let Ok(retained) = store.query_projected_history(
                    work_query,
                    &agenturm_kernel::retained_history::HistoryProjection::WorkLog,
                    None,
                    None,
                )
                && retained.snapshot_id == page.snapshot.history_snapshot_id
            {
                let continuation = retained.older_position();
                // Project the work log directly: rebuilding every pane
                // for the projected page would double the load cost this
                // swap exists to avoid.
                let refs: Vec<&Observation> = retained.observations.iter().collect();
                let work_page = session_evidence::work_log::project_session(
                    &refs,
                    agenturm_ui::WorkAgent {
                        source_id: session.harness_id.clone(),
                        session_id: session.session_id.clone(),
                        title: session.task_title.as_ref().map(|title| title.to_string()),
                    },
                    retained.snapshot_id,
                    retained.has_more,
                );
                let work_table = session_evidence::work_log::evidence_table(&work_page, true);
                if let Some(pane) = page.snapshot.panes.get_mut(&panes.activity) {
                    pane.rows = session_evidence::work_log_rows(&work_page, true);
                }
                page.evidence_tables
                    .insert(panes.activity.clone(), work_table);
                // Older paging continues through projected work rows:
                // a telemetry-only tail must not resurrect as a page.
                page.features.continuation = continuation.map(Box::new);
            }
            if matches!(view, SessionView::Usage) {
                let mut usage = usage_history::load(
                    store,
                    Some(
                        ExtensionId::parse(session.harness_id.clone())
                            .map_err(|e| e.to_string())?,
                    ),
                    Some(session.session_id.clone()),
                    page.snapshot.history_snapshot_id,
                )?;
                usage.scope = format!(
                    "{} · {} · whole session",
                    session.display_name(),
                    session.provider_label()
                );
                page.features.usage_history = Some(Box::new(usage));
            }
            if matches!(view, SessionView::Metrics) {
                page.features.metric_history = Some(Box::new(metric_history::initial(
                    store,
                    page.snapshot.history_snapshot_id,
                )?));
            }
            if matches!(
                view,
                SessionView::Overview
                    | SessionView::Details
                    | SessionView::Activity
                    | SessionView::Tools
            ) {
                page.features.inspector_panes = Box::new([
                    (SessionView::Overview, panes.overview.clone()),
                    (SessionView::Details, panes.details.clone()),
                    (SessionView::Activity, panes.activity.clone()),
                    (SessionView::Tools, panes.tools.clone()),
                ]);
            }
            page.initial_pane = match view {
                SessionView::Overview | SessionView::Metrics => Some(panes.overview),
                SessionView::Details => Some(panes.details),
                SessionView::Activity => Some(panes.activity),
                SessionView::Mcp => panes.mcp,
                SessionView::Tools => Some(panes.tools),
                SessionView::Review => panes.review,
                SessionView::Permissions => panes.permissions,
                SessionView::Usage => panes.usage,
                SessionView::Changes => panes.changes,
                SessionView::Traces => unreachable!("traces have their own projection"),
            };
            Ok(page)
        }
        HistorySelection::All(view) => {
            use agenturm_kernel::retained_history::{FindingProjection, RetainedFindingMode};

            let retained = match view {
                WorkspaceView::Traces => Some(store.query_projected_history(
                    &query,
                    &HistoryProjection::Traces { trace_id: None },
                    None,
                    None,
                )?),
                WorkspaceView::Findings => store.query_retained_findings(
                    &query,
                    FindingProjection::Findings { include_reviews },
                    None,
                    None,
                )?,
                WorkspaceView::Activity => Some(store.query_projected_history(
                    &query,
                    &HistoryProjection::WorkLog,
                    None,
                    None,
                )?),
                _ => None,
            };
            let retained_mode = if retained.is_some() {
                RetainedFindingMode::Projected
            } else {
                RetainedFindingMode::BoundedScan
            };
            let history = if let Some(retained) = retained {
                Snapshot {
                    observations: retained.observations,
                    observations_truncated: retained.has_more,
                    history_snapshot_id: retained.snapshot_id,
                    ..Snapshot::default()
                }
            } else {
                app.refresh_history_query(store, query)
            };
            let examined = history.observations.len();
            let (mut snapshot, continuation) = visible_workspace_history(history, include_reviews)?;
            let providers = session_evidence::workspace_provider_labels(&snapshot, native_sources);
            let mut ids =
                session_evidence::add_workspace_panes_with_providers(&mut snapshot, &providers);
            let host = store.local_host_data().then(|| {
                let (id, evidence) = cockpit_host::add_host_pane(&mut snapshot);
                ids.evidence.insert(id.clone(), evidence);
                id
            });
            let mut page = inspector_activity::overview_page(snapshot);
            page.features.continuation = continuation.map(Box::new);
            if view == WorkspaceView::Metrics {
                page.features.metric_history = Some(Box::new(metric_history::initial(
                    store,
                    page.snapshot.history_snapshot_id,
                )?));
            }
            if view == WorkspaceView::Usage {
                let snapshot_id = page.snapshot.history_snapshot_id;
                let roster_page = store.query_roster_sessions(&SessionQuery {
                    snapshot_id: Some(snapshot_id),
                    ..SessionQuery::latest(200)
                })?;
                let mut catalog = basic_session_catalog(store, &roster_page);
                let mut projects =
                    session_projects::load(store.session_title_store(), db, &roster_page);
                let metadata = native_session_context::load(
                    store.session_title_store(),
                    db,
                    &roster_page,
                    native_sources,
                );
                for session in &roster_page.sessions {
                    let key = native_session_context::SessionKey::for_page_session(session);
                    let Some(row) = catalog.sessions.iter_mut().find(|row| {
                        row.harness_id == session.harness_id.as_str()
                            && row.session_id == session.session_id
                    }) else {
                        continue;
                    };
                    if let Some(project) = projects.remove(&key) {
                        row.project_path = Some(project.into_boxed_str());
                        row.project_origin = Some(ProjectOrigin::OperatorTaskWorkspace);
                    } else if let Some(workspace) = metadata
                        .get(&key)
                        .and_then(|meta| meta.workspace.as_deref())
                        .map(str::trim)
                        .filter(|path| !path.is_empty())
                    {
                        row.project_path = Some(workspace.to_owned().into_boxed_str());
                        row.project_origin = Some(ProjectOrigin::NativeRecordedWorkspace);
                    }
                }
                let attributions = usage_history::attributions_from_sessions(&catalog.sessions);
                page.features.usage_history = Some(Box::new(
                    usage_history::load_workspace_with_projects(store, snapshot_id, &attributions)?,
                ));
            }
            let history_identity = store.workspace_history_identity();
            let capture_access = store.finding_capture_access();
            let telemetry_history = store.private_telemetry_history();
            let mut findings = findings::project_evidence(&page.snapshot, |row, snapshot_id| {
                findings::resolve_evidence(
                    row,
                    snapshot_id,
                    capture_access,
                    telemetry_history.as_deref(),
                    |candidate, pinned| {
                        #[cfg(any(target_os = "linux", target_os = "macos"))]
                        {
                            if capture_access != findings::FindingCaptureAccess::Allowed {
                                findings::CommandReferenceOutcome::Unsupported
                            } else {
                                investigate_cli::cockpit::finding_reference(
                                    candidate,
                                    pinned,
                                    db,
                                    history_identity.as_deref(),
                                )
                            }
                        }
                        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
                        {
                            let _ = (candidate, pinned, &history_identity);
                            findings::CommandReferenceOutcome::Unsupported
                        }
                    },
                )
            });
            if view == WorkspaceView::Findings {
                findings.retained_mode = retained_mode;
                findings.scanned = examined;
                findings::include_failed_evaluations(
                    &mut findings,
                    &page.snapshot,
                    capture_access,
                    history_identity.is_some(),
                    |source, query| store.query_selected_evals(source, query),
                );
            }
            page.features.findings = Some((ids.findings.clone(), findings));
            page.operation_tables = ids.tables;
            page.evidence_tables = ids.evidence;
            page.initial_pane = match view {
                WorkspaceView::Overview => Some(
                    ExtensionId::parse("pane.overview").expect("built-in overview ID is valid"),
                ),
                WorkspaceView::Activity => Some(ids.activity),
                WorkspaceView::Mcp => Some(ids.mcp),
                WorkspaceView::Operations => Some(ids.operations),
                WorkspaceView::Findings => Some(ids.findings),
                WorkspaceView::Host => {
                    Some(host.ok_or("Host data is unavailable from this receiver")?)
                }
                WorkspaceView::Usage => Some(ids.usage),
                WorkspaceView::Traces => Some(ids.traces),
                WorkspaceView::Metrics => None,
            };
            Ok(page)
        }
    }
}

fn visible_workspace_history(
    snapshot: Snapshot,
    include_reviews: bool,
) -> Result<(Snapshot, Option<ObservationPosition>), String> {
    let mut snapshot = workspace_history_snapshot(snapshot)?;
    let continuation = snapshot
        .observations_truncated
        .then(|| {
            snapshot
                .observations
                .first()
                .map(|row| ObservationPosition {
                    observed_at_unix_ns: row.observed_at_unix_ns,
                    harness_id: row.harness_id.as_str().into(),
                    event_id: row.event_id.clone(),
                    revision: row.revision,
                    snapshot_id: snapshot.history_snapshot_id,
                })
        })
        .flatten();
    snapshot.observations.retain(|row| {
        !matches!(row.kind, ObservationKind::TraceSpanSummary(_))
            && (include_reviews
                || !agenturm_kernel::native_review::is_codex_review_source(row.harness_id.as_str()))
    });
    Ok((snapshot, continuation))
}

fn workspace_history_snapshot(snapshot: Snapshot) -> Result<Snapshot, String> {
    if let Some(failure) = snapshot.failures.iter().find(|failure| {
        failure.extension_id.as_str() == "kernel.store"
            && failure.stage == agenturm_kernel::ExtensionStage::AdmissionRead
    }) {
        return Err(format!("History unavailable · {}", failure.message));
    }
    Ok(snapshot)
}

fn review_snapshot(page: agenturm_kernel::ObservationPage) -> Snapshot {
    Snapshot {
        observations: page.observations,
        observations_truncated: page.has_more,
        history_snapshot_id: page.snapshot_id,
        ..Snapshot::default()
    }
}

/// Executes one bounded read-only history query and returns a stable cursor
/// that can be passed back as `--before-*` to fetch the next older page.
pub fn execute_query(options: &HistoryQueryOptions) -> Result<String, String> {
    let store = Store::open_read_only(&options.db)
        .map_err(|error| format!("open existing store failed: {error}"))?;
    query_from_store(&store, options)
}

/// Reads one exact recorded turn. An omitted worker selects only workerless evidence.
pub fn execute_review(
    options: &HistoryQueryOptions,
    turn_id: &str,
    worker_id: Option<&str>,
) -> Result<String, String> {
    execute_review_with_output(options, turn_id, worker_id, &ReviewOutput::default())
}

pub fn execute_review_with_output(
    options: &HistoryQueryOptions,
    turn_id: &str,
    worker_id: Option<&str>,
    output: &ReviewOutput,
) -> Result<String, String> {
    execute_selected_review(
        options,
        &ReviewSelection {
            anchor: ReviewAnchor::Turn {
                turn_id: turn_id.into(),
                worker_id: worker_id.map(str::to_owned),
            },
            linked_traces: false,
        },
        output,
    )
}

pub fn execute_selected_review(
    options: &HistoryQueryOptions,
    selection: &ReviewSelection,
    output: &ReviewOutput,
) -> Result<String, String> {
    let store = Store::open_read_only(&options.db)
        .map_err(|error| format!("open existing store failed: {error}"))?;
    review_from_store(&store, options, selection, output)
}

/// Renders the bounded review receipt for a cockpit Review scope. The shell
/// supplies exact identifiers and a format/destination; receipt composition and
/// every grant-sensitive read stay in the app.
pub(crate) fn review_receipt_for_scope(
    store: &impl HistoryReader,
    db: &std::path::Path,
    pinned: &agenturm_ui::PinnedReviewQuery,
    format: &str,
    directory: Option<&str>,
) -> Result<String, String> {
    if store.workspace_history_identity().as_deref() != Some(&pinned.history_identity) {
        return Err("The loaded Review belongs to a different history; reopen Review".into());
    }
    if pinned
        .before
        .as_ref()
        .is_some_and(|cursor| cursor.snapshot_id != pinned.snapshot_id)
    {
        return Err("Review cursor belongs to a different snapshot".into());
    }
    let harness_id = pinned.anchor.source.as_str();
    let session_id = pinned.anchor.session.as_str();
    let turn_id = pinned.anchor.turn.as_deref();
    let worker_id = pinned.anchor.worker.as_deref();
    let output = ReviewOutput {
        format: Some(review_receipt::ReviewFormat::parse(format)?),
        directory: directory.map(PathBuf::from),
    };
    let options = HistoryQueryOptions {
        db: db.to_path_buf(),
        harness_id: Some(harness_id.to_owned()),
        session_id: Some(session_id.to_owned()),
        before: pinned.before.clone(),
        snapshot_id: Some(pinned.snapshot_id),
        limit: INSPECT_PAGE_SIZE,
    };
    if turn_id.is_none() && (!pinned.all_workers || worker_id.is_some()) {
        return Err("Exact worker session Review is unavailable; choose an exact turn".into());
    }
    let query = options.observation_query();
    let current = if let Some(turn) = turn_id {
        store.query_review_history(&query, Some(turn), Some(worker_id))
    } else {
        store.query_review_history(&query, None, worker_id.map(Some))
    }
    .map_err(|error| format!("Read review evidence failed: {error}"))?;
    let current_revisions = current.is_some();
    let mut page = match current {
        Some(page) => page,
        None => {
            let fallback = if let Some(turn) = turn_id {
                store.query_worker_turn_observations(&query, turn, worker_id)
            } else {
                store.query_observations(&query)
            };
            fallback.map_err(|error| format!("Read review evidence failed: {error}"))?
        }
    };
    if page.snapshot_id != pinned.snapshot_id
        || store.workspace_history_identity().as_deref() != Some(&pinned.history_identity)
    {
        return Err("Review history changed during the read; reopen Review".into());
    }
    if turn_id.is_none() {
        page.observations.retain(|row| {
            !matches!(row.kind, ObservationKind::TraceSpanSummary(_))
                && (pinned.include_reviews
                    || !agenturm_kernel::native_review::is_codex_review_source(
                        row.harness_id.as_str(),
                    ))
        });
    }
    let events: Vec<_> = page
        .observations
        .iter()
        .map(|row| ObservationPosition {
            observed_at_unix_ns: row.observed_at_unix_ns,
            harness_id: row.harness_id.as_str().into(),
            event_id: row.event_id.clone(),
            revision: row.revision,
            snapshot_id: page.snapshot_id,
        })
        .collect();
    if events != pinned.events {
        return Err("The loaded Review page changed or was pruned; reopen Review before copying or exporting".into());
    }
    let snapshot = page.snapshot_id;
    let mut data = history_page_data(page);
    if let Some(identity) = store.workspace_history_identity() {
        data["history_identity"] = serde_json::json!(identity);
    }
    data["review_version"] = pinned
        .version
        .map(|version| {
            serde_json::json!({
                "receipt_sequence": version.receipt_sequence,
                "retained_observations": version.retained_observations,
            })
        })
        .unwrap_or(serde_json::Value::Null);
    data["page_before"] =
        serde_json::to_value(&pinned.before).map_err(|_| "Cannot encode Review cursor")?;
    review_receipt::render(
        data,
        review_receipt::ReviewScope {
            harness_id,
            session_id,
            turn_id,
            trace_id: None,
            worker_id,
            historical: !current_revisions,
        },
        snapshot,
        &output,
    )
}

fn query_from_store(
    store: &impl ObservationStore,
    options: &HistoryQueryOptions,
) -> Result<String, String> {
    let page = store
        .query_observations(&options.observation_query())
        .map_err(|error| format!("query store failed: {error}"))?;
    let data = history_page_data(page);
    serde_json::to_string_pretty(&data).map_err(|_| "serialize history query failed".into())
}

fn review_from_store(
    store: &impl HistoryReader,
    options: &HistoryQueryOptions,
    selection: &ReviewSelection,
    output: &ReviewOutput,
) -> Result<String, String> {
    let harness_id = options
        .harness_id
        .as_deref()
        .ok_or("Review requires a source ID")?;
    let session_id = options
        .session_id
        .as_deref()
        .ok_or("Review requires a session ID")?;
    let query = options.observation_query();
    let (turn_id, worker_id, trace_id, page, historical) = match &selection.anchor {
        ReviewAnchor::StandaloneTrace {
            trace_id,
            worker_id,
        } => {
            let page = store.query_standalone_trace(&agenturm_store::StandaloneTraceQuery {
                source_id: ExtensionId::parse(harness_id).map_err(|error| error.to_string())?,
                session_id: session_id.into(),
                trace_id: trace_id.clone(),
                worker_id: worker_id.clone(),
                snapshot_id: query.snapshot_id,
                before: query.before.clone(),
                limit: query.limit,
            })?;
            (None, worker_id.clone(), Some(trace_id.clone()), page, true)
        }

        ReviewAnchor::Turn { turn_id, worker_id } => {
            let current = if selection.linked_traces {
                None
            } else {
                store
                    .query_review_history(&query, Some(turn_id), Some(worker_id.as_deref()))
                    .map_err(|error| format!("query review history failed: {error}"))?
            };
            let historical = current.is_none();
            let page = match current {
                Some(page) => page,
                None => {
                    let fallback = if selection.linked_traces {
                        store.query_linked_turn_traces(&query, turn_id, worker_id.as_deref())
                    } else {
                        store.query_worker_turn_observations(&query, turn_id, worker_id.as_deref())
                    };
                    fallback.map_err(|error| format!("query store failed: {error}"))?
                }
            };
            (
                Some(turn_id.clone()),
                worker_id.clone(),
                None,
                page,
                historical,
            )
        }
        ReviewAnchor::Trace {
            trace_id,
            trace_source_id,
            expected_worker_id,
        } => {
            let resolved = store
                .review_trace_turn(&TraceReviewQuery {
                    page: query,
                    trace_source_id: trace_source_id.clone(),
                    trace_id: trace_id.clone(),
                    expected_worker_id: expected_worker_id.clone(),
                    linked_traces: selection.linked_traces,
                })?
                .ok_or("Trace has no unique explicit turn for the selected native scope at this snapshot")?;
            (
                Some(resolved.turn_id),
                resolved.worker_id,
                None,
                resolved.page,
                true,
            )
        }
    };
    let scope = review_receipt::ReviewScope {
        harness_id,
        session_id,
        turn_id: turn_id.as_deref(),
        trace_id: trace_id.as_deref(),
        worker_id: worker_id.as_deref(),
        historical,
    };
    let snapshot = page.snapshot_id;
    let mut data = history_page_data(page);
    if let Some(identity) = store.workspace_history_identity() {
        data["history_identity"] = serde_json::json!(identity);
    }
    review_receipt::render(data, scope, snapshot, output)
}

fn history_page_data(page: agenturm_kernel::ObservationPage) -> serde_json::Value {
    let next_before = page
        .has_more
        .then(|| {
            page.observations.first().map(|row| ObservationPosition {
                observed_at_unix_ns: row.observed_at_unix_ns,
                harness_id: row.harness_id.as_str().to_owned(),
                event_id: row.event_id.clone(),
                revision: row.revision,
                snapshot_id: page.snapshot_id,
            })
        })
        .flatten();
    let next_before = next_before.map(|position| {
        serde_json::json!({
            "observed_at_unix_ns":position.observed_at_unix_ns.to_string(),
            "harness_id":position.harness_id,
            "event_id":position.event_id,
            "revision":position.revision,
            "snapshot_id":position.snapshot_id.to_string(),
        })
    });
    let observations = page
        .observations
        .iter()
        .map(|row| {
            let kind = match &row.kind {
                ObservationKind::SessionStarted => serde_json::json!({"kind":"session_started"}),
                ObservationKind::SessionEnded => serde_json::json!({"kind":"session_ended"}),
                ObservationKind::Activity { category } => {
                    serde_json::json!({"kind":"activity", "category":category})
                }
                ObservationKind::Tool { category, result, .. } => {
                    serde_json::json!({"kind":"tool", "category":category, "result":result})
                }
                ObservationKind::FileEdit(edit) => serde_json::json!({
                    "kind":"file_edit", "added":edit.added, "updated":edit.updated,
                    "deleted":edit.deleted, "moved":edit.moved,
                }),
                ObservationKind::FileChange(change) => serde_json::json!({
                    "kind":"file_change", "files":change.files, "digest":change.digest,
                }),
                ObservationKind::McpCall {
                    server,
                    tool,
                    method,
                    duration_ns,
                    result,
                } => serde_json::json!({
                    "kind":"mcp_call", "server":server, "tool":tool,
                    "method":method.as_str(), "duration_ns":duration_ns.map(|nanos| nanos.to_string()),
                    "result":result,
                }),
                ObservationKind::TraceSpanSummary(_) | ObservationKind::OtlpActivityLog(_) | ObservationKind::OtlpErrorLog(_) | ObservationKind::InternalReview(_) | ObservationKind::NativeRequest(_) | ObservationKind::PermissionDecision(_) | ObservationKind::MetricPoint(_) | ObservationKind::MetricDescriptor(_) => serde_json::to_value(&row.kind)
                    .expect("typed metric metadata serializes"),
                ObservationKind::TraceSpan(span) => {
                    let mut evidence = serde_json::json!({
                        "kind":"trace_span", "trace_id":span.trace_id, "span_id":span.span_id,
                        "parent_span_id":span.parent_span_id,
                        "started_at_unix_ns":span.started_at_unix_ns.to_string(),
                        "status":span.status.as_str(),
                    });
                    if let Some(target) = &span.target_source_id {
                        evidence["target_source_id"] = serde_json::json!(target);
                    }
                    if let Some(operation) = &span.target_operation_id {
                        evidence["target_operation_id"] = serde_json::json!(operation);
                    }
                    evidence
                }
                ObservationKind::TraceProgress(progress) => {
                    let mut evidence = serde_json::json!(progress);
                    evidence["kind"] = serde_json::json!("trace_progress");
                    evidence
                }
                ObservationKind::Lifecycle { state, reason_code } => {
                    serde_json::json!({"kind":"lifecycle", "state":state, "reason_code":reason_code})
                }
                ObservationKind::Check { category, result } => {
                    serde_json::json!({"kind":"check", "category":category, "result":result})
                }
                ObservationKind::PullRequestRaised { repository, number } => {
                    serde_json::json!({"kind":"pull_request_raised", "repository":repository, "number":number})
                }
                ObservationKind::Relationship {
                    relationship_kind,
                    parent_session_id,
                } => {
                    serde_json::json!({"kind":"relationship", "relationship_kind":relationship_kind, "parent_session_id":parent_session_id})
                }
                ObservationKind::WorkerSpawn(spawn) => {
                    serde_json::json!({"kind":"worker_spawn", "child_worker_id":spawn.child_worker_id})
                }
                ObservationKind::WorkerLaunch(launch) => {
                    serde_json::json!({"kind":"worker_launch", "child_worker_id":launch.child_worker_id})
                }
                ObservationKind::Message { role } => {
                    serde_json::json!({"kind":"message", "role":role})
                }
                ObservationKind::CreditUsage { nanocredits } => {
                    serde_json::json!({"kind":"credit_usage", "nanocredits":nanocredits})
                }
                ObservationKind::ReportedCost(cost) => {
                    let mut evidence = serde_json::json!({
                        "kind":"reported_cost", "currency":cost.currency,
                        "nanounits":cost.nanounits.to_string(), "span":cost.span,
                    });
                    if let Some(origin) = cost.native_origin {
                        evidence["native_origin"] = serde_json::json!(origin);
                    }
                    evidence
                }
                ObservationKind::HostSample(sample) => serde_json::json!({"kind":"host_sample", "sample":sample}),
                ObservationKind::SpanTokenUsage(usage) => {
                    let mut evidence = serde_json::json!(usage);
                    evidence["kind"] = serde_json::json!("span_token_usage");
                    evidence
                }
                ObservationKind::Diagnostic { code, severity } => {
                    serde_json::json!({"kind":"diagnostic", "code":code, "severity":severity})
                }
                ObservationKind::Usage {
                    input_tokens,
                    output_tokens,
                    cache_read_tokens,
                    cache_write_tokens,
                    total_tokens,
                } => serde_json::json!({
                    "kind":"usage", "input_tokens":input_tokens,
                    "output_tokens":output_tokens,
                    "cache_read_tokens":cache_read_tokens,
                    "cache_write_tokens":cache_write_tokens,
                    "total_tokens":total_tokens,
                }),
                ObservationKind::ArtifactRevision(artifact) => {
                    let mut evidence = serde_json::json!(artifact);
                    evidence["kind"] = serde_json::json!("artifact_revision");
                    evidence
                }
            };
            serde_json::json!({
                "harness_id":row.harness_id.as_str(),
                "event_id":row.event_id,
                "revision":row.revision,
                "observed_at_unix_ns":row.observed_at_unix_ns.to_string(),
                "identity": {
                    "scope":match row.identity.scope {
                        agenturm_kernel::ObservationScope::Source => "source",
                        agenturm_kernel::ObservationScope::Session => "session",
                    },
                    "session_id":row.identity.session_id,
                    "worker_id":row.identity.worker_id,
                    "turn_id":row.identity.turn_id,
                    "operation_id":row.identity.operation_id,
                },
                "observation":kind,
            })
        })
        .collect::<Vec<_>>();
    serde_json::json!({
        "observations":observations,
        "has_more":page.has_more,
        "next_before":next_before,
    })
}

pub fn execute_collect(options: &ConfiguredCollectOptions) -> Result<CollectionReport, String> {
    let mut collector = ConfiguredCollector::open(options)?;
    Ok(collector.refresh())
}

pub fn execute_watch(
    options: &ConfiguredCollectOptions,
    interval: Duration,
) -> Result<WatchReport, String> {
    if interval < Duration::from_millis(100) || interval > Duration::from_secs(60) {
        return Err("watch interval must be between 100 milliseconds and 60 seconds".into());
    }
    let stop = Arc::new(AtomicBool::new(false));
    let _signals = WatchSignalRegistrations::new(Arc::clone(&stop))?;
    let collector = ConfiguredCollector::open_with_stop(options, Some(&stop))?;
    // Only the generated service enables this endpoint. Standalone watches
    // keep their existing listener-free behavior and retention configuration.
    if std::env::var_os("AGENTURM_COLLECTOR_OTLP").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return watch_collector(collector, interval, &stop);
    }
    collector.check_telemetry_source_available()?;
    let stdout = std::io::stdout();
    let mut output = stdout.lock();
    local_collector::run(
        collector,
        interval,
        false,
        &stop,
        |error| eprintln!("Local OTLP receiver unavailable: {error}"),
        |_| {},
        |report| {
            writeln!(output, "{}", report.summary.trim_end())
                .and_then(|()| output.flush())
                .map_err(|error| format!("write collection report failed: {error}"))
        },
    )
}

fn watch_collector<S: ObservationStore>(
    mut collector: ConfiguredCollector<S>,
    interval: Duration,
    stop: &Arc<AtomicBool>,
) -> Result<WatchReport, String> {
    let mut cycles = 0usize;
    let mut had_failures = false;
    let stdout = std::io::stdout();
    let mut output = stdout.lock();
    let mut first_cycle = true;
    loop {
        if !first_cycle && stop.load(Ordering::Relaxed) {
            break;
        }
        first_cycle = false;
        let report = collector.refresh();
        had_failures |= report.has_failures();
        writeln!(output, "{}", report.summary.trim_end())
            .map_err(|error| format!("write collection report failed: {error}"))?;
        output
            .flush()
            .map_err(|error| format!("flush collection report failed: {error}"))?;
        cycles += 1;

        if stop.load(Ordering::Relaxed) {
            break;
        }

        let deadline = Instant::now() + interval;
        loop {
            let now = Instant::now();
            if stop.load(Ordering::Relaxed) || now >= deadline || collector.watch_due(now) {
                break;
            }
            let until_watch = collector
                .watch_next_deadline()
                .map_or(Duration::MAX, |at| at.saturating_duration_since(now));
            let wait = deadline
                .saturating_duration_since(now)
                .min(until_watch)
                .min(Duration::from_millis(25));
            thread::sleep(wait);
        }
    }
    drop(output);
    Ok(WatchReport {
        cycles,
        had_failures,
    })
}

struct WatchSignalRegistrations(Vec<signal_hook::SigId>);

impl WatchSignalRegistrations {
    fn new(stop: Arc<AtomicBool>) -> Result<Self, String> {
        let interrupt = signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&stop))
            .map_err(|error| format!("register interrupt handler failed: {error}"))?;
        let mut registrations = Self(vec![interrupt]);
        #[cfg(unix)]
        {
            let terminate = signal_hook::flag::register(signal_hook::consts::SIGTERM, stop)
                .map_err(|error| format!("register termination handler failed: {error}"))?;
            registrations.0.push(terminate);
        }
        Ok(registrations)
    }
}

impl Drop for WatchSignalRegistrations {
    fn drop(&mut self) {
        for registration in self.0.drain(..) {
            signal_hook::low_level::unregister(registration);
        }
    }
}

type CatalogMaintenance<S> = fn(&mut S) -> Result<bool, String>;
type BoundedMaintenance<S> = fn(&mut S, &std::path::Path) -> Result<(), String>;

fn advance_local_history_indexes(store: &mut Store) -> Result<bool, String> {
    let start = Instant::now();
    // Give both indexes a bounded slot under the same writer lease. Each
    // step commits independently and collection can continue between ticks.
    for _ in 0..4 {
        let catalog = store
            .backfill_session_catalog(4096)
            .map_err(|error| format!("Session catalog backfill could not advance: {error}"))?;
        let requests = store
            .backfill_request_index(32)
            .map_err(|error| format!("Request index backfill could not advance: {error}"))?;
        if catalog.ready && requests.ready {
            return Ok(true);
        }
        if start.elapsed() >= Duration::from_millis(50) {
            break;
        }
    }
    Ok(false)
}

pub struct ConfiguredCollector<S = Store> {
    kernel: Kernel,
    store: S,
    source_ids: Vec<ExtensionId>,
    startup_failures: BTreeMap<ExtensionId, String>,
    pending_sources: BTreeMap<ExtensionId, (ProcessConfig, Instant)>,
    starting_sources: BTreeSet<ExtensionId>,
    stop_flag: Option<Arc<AtomicBool>>,
    defer_source_start: bool,
    plugin_host: PathBuf,
    follow: Option<FollowSources>,
    native_scope: Option<discovery::FollowDiscovery>,
    explicit_sources: Vec<ConfiguredSource>,
    omitted_explicit: usize,
    database: PathBuf,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    validate_local_database: bool,
    next_scan: Instant,
    watch: Option<local_collector_watch::CollectorWatch>,
    catalog_maintenance: Option<CatalogMaintenance<S>>,
    bounded_maintenance: Option<BoundedMaintenance<S>>,
    backfill_jobs: Option<backfill::Jobs>,
    host_capture: Option<host_cli::HostCaptureSchedule>,
}

impl content_preview::ContentSourceConfig for ConfiguredCollector {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn resolve_content_source(
        &self,
        id: &ExtensionId,
    ) -> Result<agenturm_content::ResolvedSource, String> {
        self.follow
            .as_ref()
            .ok_or("The active collector has no follow source configuration")?
            .content_source(&self.plugin_host, id)
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn content_provider_registry(&self) -> agenturm_content::ContentProviderRegistry {
        let explicit = self
            .explicit_sources
            .iter()
            .map(|source| source.plugin_id.as_str());
        let catalog = self
            .follow
            .iter()
            .flat_map(|follow| follow.catalog.keys().map(String::as_str));
        content_provider_registry_for_plugins(explicit.chain(catalog))
    }
}

impl ConfiguredCollector {
    fn check_telemetry_source_available(&self) -> Result<(), String> {
        if self.source_ids.iter().any(|id| id.as_str() == "otlp.local") {
            return Err("The collector reserves the otlp.local source ID for telemetry".into());
        }
        Ok(())
    }

    pub fn open(options: &ConfiguredCollectOptions) -> Result<Self, String> {
        Self::open_with_stop(options, None)
    }

    fn open_with_stop(
        options: &ConfiguredCollectOptions,
        stop: Option<&Arc<AtomicBool>>,
    ) -> Result<Self, String> {
        let config = load_collection_config(&options.config)?;
        let database = std::path::absolute(&options.db)
            .map_err(|error| format!("resolve database path failed: {error}"))?;
        #[cfg(target_os = "linux")]
        if let Some(follow) = &config.follow {
            validate_source_root_isolation(&database, follow.selection.roots())?;
        }
        let store = Store::open_collector(&database)
            .map_err(|error| format!("open store failed: {error}"))?;
        Self::with_local_store(config, database, store, stop)
    }

    fn with_local_store(
        config: ValidatedCollectionConfig,
        database: PathBuf,
        store: Store,
        stop: Option<&Arc<AtomicBool>>,
    ) -> Result<Self, String> {
        let mut collector = Self::with_store(config, database, store, stop)?;
        collector.catalog_maintenance = Some(advance_local_history_indexes);
        collector.bounded_maintenance =
            Some(local_collector::advance_collector_bounded_maintenance);
        collector.backfill_jobs = stop.map(|_| backfill::Jobs::new(&collector.database));
        collector
            .store
            .initialize_managed_retention()
            .map_err(|error| format!("disable managed age retention failed: {error}"))?;
        Ok(collector)
    }

    fn with_local_store_deferred(
        config: ValidatedCollectionConfig,
        database: PathBuf,
        store: Store,
        stop: Option<&Arc<AtomicBool>>,
    ) -> Result<Self, String> {
        let mut collector = Self::with_store_mode(config, database, store, stop, true)?;
        collector.catalog_maintenance = Some(advance_local_history_indexes);
        collector.bounded_maintenance =
            Some(local_collector::advance_collector_bounded_maintenance);
        collector.backfill_jobs = stop.map(|_| backfill::Jobs::new(&collector.database));
        collector
            .store
            .initialize_managed_retention()
            .map_err(|error| format!("disable managed age retention failed: {error}"))?;
        Ok(collector)
    }
}

impl<S: ObservationStore> ConfiguredCollector<S> {
    fn with_store(
        config: ValidatedCollectionConfig,
        database: PathBuf,
        store: S,
        stop: Option<&Arc<AtomicBool>>,
    ) -> Result<Self, String> {
        Self::with_store_mode(config, database, store, stop, false)
    }

    fn with_store_mode(
        config: ValidatedCollectionConfig,
        database: PathBuf,
        store: S,
        stop: Option<&Arc<AtomicBool>>,
        defer_source_start: bool,
    ) -> Result<Self, String> {
        let watch_roots: Vec<PathBuf> = if let Some(follow) = &config.follow {
            follow
                .selection
                .roots()
                .map(|root| root.to_path_buf())
                .collect()
        } else {
            config
                .sources
                .iter()
                .map(|source| source.source_root.clone())
                .collect()
        };
        let watch = (stop.is_some() && !watch_roots.is_empty()).then(|| {
            local_collector_watch::CollectorWatch::start(
                &watch_roots,
                local_collector_watch::WatchConfig::from_env(),
            )
        });
        let mut collector = Self {
            kernel: Kernel::new(),
            store,
            source_ids: Vec::with_capacity(config.sources.len()),
            startup_failures: BTreeMap::new(),
            pending_sources: BTreeMap::new(),
            starting_sources: BTreeSet::new(),
            stop_flag: stop.cloned(),
            defer_source_start,
            plugin_host: config.plugin_host,
            native_scope: config.native_scope,
            explicit_sources: Vec::new(),
            omitted_explicit: 0,
            follow: config.follow,
            database,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            validate_local_database: true,
            next_scan: Instant::now() + FOLLOW_INTERVAL,
            watch,
            catalog_maintenance: None,
            bounded_maintenance: None,
            backfill_jobs: None,
            host_capture: config.host_capture,
        };
        if collector.follow.is_some() {
            for source in config.sources {
                collector.add_source(source, defer_source_start)?;
            }
        } else {
            collector.explicit_sources = config.sources;
            for source in collector.select_explicit_sources()? {
                collector.add_source(source, defer_source_start)?;
            }
        }
        Ok(collector)
    }

    fn add_source(&mut self, source: ConfiguredSource, defer_start: bool) -> Result<(), String> {
        let source_id = ExtensionId::parse(source.source_id.clone())
            .map_err(|error| format!("invalid source ID: {error}"))?;
        self.source_ids.push(source_id.clone());
        if self
            .stop_flag
            .as_ref()
            .is_some_and(|stop| stop.load(Ordering::Relaxed))
        {
            self.startup_failures.insert(
                source_id,
                "startup skipped because shutdown was requested".into(),
            );
            return Ok(());
        }
        let mut config = ProcessConfig::new(
            self.plugin_host.clone(),
            source.adapter,
            source.source_root,
            source.source_id,
            source.plugin_id,
        )
        .with_observation_format(source.observation_format);
        if let Some(sha256) = source.artifact_sha256 {
            config = config.with_artifact_sha256(sha256);
        }
        if let Some(features) = source.features {
            config = config.with_expected_features(features);
        }
        if let Some(stop) = &self.stop_flag {
            config = config.with_stop_flag(Arc::clone(stop));
        }
        if defer_start {
            self.pending_sources
                .insert(source_id, (config, Instant::now()));
            return Ok(());
        }
        match ProcessSource::spawn(config.clone()) {
            Ok(adapter) => {
                if let Err(error) = self
                    .kernel
                    .register_source_adapter(source_id.clone(), adapter)
                {
                    self.startup_failures.insert(source_id, error.to_string());
                }
            }
            Err(error) => {
                self.startup_failures
                    .insert(source_id.clone(), error.to_string());
                if self.stop_flag.is_some() {
                    self.pending_sources
                        .insert(source_id, (config, Instant::now() + Duration::from_secs(1)));
                }
            }
        }
        Ok(())
    }

    fn select_explicit_sources(&mut self) -> Result<Vec<ConfiguredSource>, String> {
        let mut sources = Vec::new();
        let mut transcripts = BTreeMap::<&str, Vec<_>>::new();
        let cutoff = std::time::SystemTime::now() - discovery::BACKFILL_WINDOW;
        for source in &self.explicit_sources {
            if source
                .source_root
                .extension()
                .is_none_or(|ext| ext != "jsonl")
            {
                sources.push(source.clone());
                continue;
            }
            if let Some(scope) = &self.native_scope
                && !scope.allows_native_transcript(&source.plugin_id, &source.source_root)?
            {
                continue;
            }
            match source
                .source_root
                .metadata()
                .and_then(|metadata| metadata.modified())
            {
                Ok(updated) if updated >= cutoff => transcripts
                    .entry(&source.plugin_id)
                    .or_default()
                    .push((std::cmp::Reverse(updated), &source.source_root, source)),
                Ok(_) => {}
                Err(_) => sources.push(source.clone()),
            }
        }
        for members in transcripts.values_mut() {
            members.sort_unstable_by(|left, right| (&left.0, left.1).cmp(&(&right.0, right.1)));
            sources.extend(
                members
                    .iter()
                    .take(discovery::DEFAULT_SESSIONS_PER_HARNESS)
                    .map(|(_, _, source)| (*source).clone()),
            );
        }
        self.omitted_explicit = self.explicit_sources.len().saturating_sub(sources.len());
        Ok(sources)
    }

    fn rescan_sources(&mut self) -> Result<(), String> {
        let selected = if let Some(follow) = &mut self.follow {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            if self.validate_local_database {
                validate_source_root_isolation(&self.database, follow.selection.roots())?;
            }
            follow.resolve()?
        } else {
            self.select_explicit_sources()?
        };
        let selected_ids = selected
            .iter()
            .map(|source| source.source_id.as_str())
            .collect::<BTreeSet<_>>();
        let old_ids = self
            .source_ids
            .iter()
            .map(|id| id.as_str().to_owned())
            .collect::<BTreeSet<_>>();
        self.source_ids.retain(|id| {
            if selected_ids.contains(id.as_str()) {
                return true;
            }
            self.kernel.unregister_source_adapter(id);
            self.pending_sources.remove(id);
            self.startup_failures.remove(id);
            false
        });
        for source in selected {
            if !old_ids.contains(&source.source_id) {
                self.add_source(source, self.defer_source_start)?;
            }
        }
        Ok(())
    }

    pub fn refresh(&mut self) -> CollectionReport {
        let now = Instant::now();
        let scan_enabled = (self.follow.is_some() || !self.explicit_sources.is_empty())
            && self.stop_flag.is_some()
            && !self
                .stop_flag
                .as_ref()
                .is_some_and(|stop| stop.load(Ordering::Relaxed));
        let scan_due = if scan_enabled {
            if let Some(watch) = &self.watch {
                watch.take_due(now).is_some()
            } else if now >= self.next_scan {
                self.next_scan = now + FOLLOW_INTERVAL;
                true
            } else {
                false
            }
        } else {
            false
        };
        let discovery_failure = if scan_due {
            let failure = self.rescan_sources().err();
            if let Some(watch) = &self.watch {
                watch.reauthorize_if_changed();
            }
            failure
        } else {
            None
        };
        if !self.defer_source_start {
            self.retry_pending_sources();
        }
        // Collection reports consume admission statuses and failures only.
        // Avoid reloading the full retained observation window and running
        // extension evaluation on every collector tick.
        if let Some(jobs) = &mut self.backfill_jobs {
            jobs.before_poll(&mut self.kernel);
        }
        let snapshot = self.kernel.admit_with_store(&mut self.store);
        let shutdown_requested = self
            .stop_flag
            .as_ref()
            .is_some_and(|stop| stop.load(Ordering::Relaxed));
        let host_capture = if shutdown_requested {
            None
        } else {
            self.host_capture
                .as_mut()
                .and_then(|capture| capture.capture_due(&mut self.store))
        };
        let mut report = build_collection_report_with_discovery(
            &self.source_ids,
            &self.startup_failures,
            &snapshot,
            shutdown_requested,
            discovery_failure,
            host_capture,
        );
        if let Some(jobs) = &mut self.backfill_jobs
            && let Err(message) = jobs.after_poll(&self.source_ids, &snapshot)
        {
            report.summary.push_str(&format!("{message}\n"));
            report.global_failures.push(message);
        }
        if !shutdown_requested && let Some(advance) = self.catalog_maintenance {
            match advance(&mut self.store) {
                Ok(true) => self.catalog_maintenance = None,
                Ok(false) => {}
                Err(message) => {
                    report.summary.push_str(&format!("{message}\n"));
                    report.global_failures.push(message);
                }
            }
        }
        // Pending session/request index backfill is pressure: skip bounded
        // maintenance until both local history indexes are ready.
        if !shutdown_requested
            && self.catalog_maintenance.is_none()
            && !report.has_failures()
            && let Some(advance) = self.bounded_maintenance
            && let Err(message) = advance(&mut self.store, &self.database)
        {
            report.summary.push_str(&format!("{message}\n"));
            report.global_failures.push(message);
        }
        if let Some(follow) = &self.follow {
            report.discovery = Some(follow.coverage);
            report.summary.push_str(&follow.coverage.notice());
            report.summary.push('\n');
        }
        if self.omitted_explicit > 0 {
            report.summary.push_str(&format!(
                "{} transcript(s) outside backfill scope\n",
                self.omitted_explicit
            ));
        }
        report
    }

    pub(crate) fn watch_due(&self, now: Instant) -> bool {
        self.watch.as_ref().is_some_and(|watch| watch.due(now))
    }

    pub(crate) fn watch_next_deadline(&self) -> Option<Instant> {
        self.watch
            .as_ref()
            .map(|watch| watch.next_deadline(Instant::now()))
    }

    #[allow(dead_code)]
    pub(crate) fn request_watch_rescan(&self) {
        if let Some(watch) = &self.watch {
            watch.request_rescan();
        }
    }

    #[allow(dead_code)]
    pub(crate) fn reauthorize_watch(&self) {
        if let Some(watch) = &self.watch {
            watch.reauthorize();
        }
    }

    fn retry_pending_sources(&mut self) {
        let Some(stop) = &self.stop_flag else {
            return;
        };
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let now = Instant::now();
        let due = self
            .pending_sources
            .iter()
            .filter(|(_, (_, retry_at))| *retry_at <= now)
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        for id in due {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let Some((config, _)) = self.pending_sources.get(&id).cloned() else {
                continue;
            };
            match ProcessSource::spawn(config) {
                Ok(adapter) => match self.kernel.register_source_adapter(id.clone(), adapter) {
                    Ok(()) => {
                        self.pending_sources.remove(&id);
                        self.startup_failures.remove(&id);
                    }
                    Err(error) => {
                        self.pending_sources.remove(&id);
                        self.startup_failures.insert(id, error.to_string());
                    }
                },
                Err(error) => {
                    if let Some((_, retry_at)) = self.pending_sources.get_mut(&id) {
                        *retry_at = Instant::now() + Duration::from_secs(1);
                    }
                    self.startup_failures.insert(id, error.to_string());
                }
            }
        }
    }

    pub(crate) fn take_pending_source_starts(&mut self) -> Vec<(ExtensionId, ProcessConfig)> {
        if !self.defer_source_start
            || self
                .stop_flag
                .as_ref()
                .is_none_or(|stop| stop.load(Ordering::Relaxed))
        {
            return Vec::new();
        }
        let now = Instant::now();
        let due = self
            .pending_sources
            .iter()
            .filter(|(id, (_, retry_at))| *retry_at <= now && !self.starting_sources.contains(*id))
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        due.into_iter()
            .filter_map(|id| {
                let (config, _) = self.pending_sources.get(&id)?.clone();
                self.starting_sources.insert(id.clone());
                Some((id, config))
            })
            .collect()
    }

    #[cfg(test)]
    fn source_start_in_flight(&self) -> bool {
        !self.starting_sources.is_empty()
    }

    pub(crate) fn complete_pending_source_start(
        &mut self,
        id: ExtensionId,
        config: ProcessConfig,
        result: Result<ProcessSource, String>,
    ) {
        self.starting_sources.remove(&id);
        if !self.pending_sources.contains_key(&id) {
            return;
        }
        if self
            .stop_flag
            .as_ref()
            .is_some_and(|stop| stop.load(Ordering::Relaxed))
        {
            self.pending_sources.remove(&id);
            return;
        }
        match result {
            Ok(adapter) => match self.kernel.register_source_adapter(id.clone(), adapter) {
                Ok(()) => {
                    self.pending_sources.remove(&id);
                    self.startup_failures.remove(&id);
                }
                Err(error) => {
                    self.pending_sources.remove(&id);
                    self.startup_failures.insert(id, error.to_string());
                }
            },
            Err(error) => {
                if let Some((pending_config, retry_at)) = self.pending_sources.get_mut(&id) {
                    *pending_config = config;
                    *retry_at = Instant::now() + Duration::from_secs(1);
                }
                self.startup_failures.insert(id, error);
            }
        }
    }
}

#[cfg(test)]
fn build_collection_report(
    source_ids: &[ExtensionId],
    startup_failures: &BTreeMap<ExtensionId, String>,
    snapshot: &Snapshot,
    shutdown_requested: bool,
) -> CollectionReport {
    build_collection_report_with_discovery(
        source_ids,
        startup_failures,
        snapshot,
        shutdown_requested,
        None,
        None,
    )
}

fn build_collection_report_with_discovery(
    source_ids: &[ExtensionId],
    startup_failures: &BTreeMap<ExtensionId, String>,
    snapshot: &Snapshot,
    shutdown_requested: bool,
    discovery_failure: Option<String>,
    host_capture: Option<host_cli::HostCaptureResult>,
) -> CollectionReport {
    let mut lines = Vec::with_capacity(source_ids.len());
    let mut failed_sources = 0;
    let mut global_failures = Vec::new();
    let storage_id = ExtensionId::parse("kernel.store").expect("storage extension ID is valid");
    for failure in snapshot
        .failures
        .iter()
        .filter(|failure| failure.extension_id == storage_id)
    {
        global_failures.push(format!("{:?}: {}", failure.stage, failure.message));
    }
    let source_count = source_ids.len() + usize::from(host_capture.is_some());
    for source_id in source_ids {
        if let Some(message) = startup_failures.get(source_id) {
            if shutdown_requested
                && (message == "source operation cancelled"
                    || message == "startup skipped because shutdown was requested")
            {
                lines.push(format!(
                    "{}: startup cancelled by shutdown",
                    source_id.as_str()
                ));
                continue;
            }
            failed_sources += 1;
            lines.push(format!("{}: startup failed: {message}", source_id.as_str()));
            continue;
        }
        if let Some(failure) = snapshot
            .failures
            .iter()
            .find(|failure| failure.extension_id == *source_id)
        {
            if shutdown_requested && failure.message == "source operation cancelled" {
                lines.push(format!(
                    "{}: poll cancelled by shutdown",
                    source_id.as_str()
                ));
                continue;
            }
            failed_sources += 1;
            lines.push(format!(
                "{}: {:?}: {}",
                source_id.as_str(),
                failure.stage,
                failure.message
            ));
            continue;
        }
        match snapshot.admissions.get(source_id) {
            Some(status) => {
                let outcome = if status.replay {
                    format!("replay confirmed ({} newly inserted)", status.inserted)
                } else {
                    format!("committed {} observation(s)", status.inserted)
                };
                lines.push(format!(
                    "{}: {outcome}, skipped {} validated fact(s) without a stored projection, ACK sent={}",
                    source_id.as_str(),
                    status.skipped_unprojected_facts,
                    status.source_ack_sent
                ));
            }
            None => {
                if snapshot
                    .backfill
                    .get(source_id)
                    .is_some_and(|job| job.state == agenturm_kernel::BackfillState::Cancelled)
                {
                    lines.push(format!("{}: backfill cancelled", source_id.as_str()));
                    continue;
                }
                if shutdown_requested {
                    lines.push(format!(
                        "{}: poll cancelled by shutdown",
                        source_id.as_str()
                    ));
                    continue;
                }
                failed_sources += 1;
                lines.push(format!("{}: no admission result", source_id.as_str()));
            }
        }
    }
    if let Some(capture) = host_capture {
        let source = capture.source.as_str();
        match capture.inserted {
            Ok(inserted) => lines.push(format!("{source}: committed {inserted} host sample(s)")),
            Err(error) => {
                failed_sources += 1;
                lines.push(format!("{source}: host capture failed: {error}"));
            }
        }
    }
    let global_summary = global_failures
        .iter()
        .map(|failure| format!("storage: {failure}"))
        .collect::<Vec<_>>();
    let mut all_lines = lines;
    all_lines.extend(global_summary);
    if let Some(error) = discovery_failure {
        let failure = format!("discovery: {error}");
        all_lines.push(failure.clone());
        global_failures.push(failure);
    }
    let source_failure_word = if failed_sources == 1 {
        "failure"
    } else {
        "failures"
    };
    let global_failure_word = if global_failures.len() == 1 {
        "failure"
    } else {
        "failures"
    };
    let source_word = if source_count == 1 {
        "source"
    } else {
        "sources"
    };
    CollectionReport {
        summary: format!(
            "{} {source_word} checked; {} source {source_failure_word}; {} global {global_failure_word}\n{}\n",
            source_count,
            failed_sources,
            global_failures.len(),
            all_lines.join("\n")
        ),
        failed_sources,
        global_failures,
        discovery: None,
    }
}

fn load_collection_config(path: &std::path::Path) -> Result<ValidatedCollectionConfig, String> {
    load_collection_config_mode(path, true)
}

fn load_collection_config_mode(
    path: &std::path::Path,
    select_follow_members: bool,
) -> Result<ValidatedCollectionConfig, String> {
    let file =
        File::open(path).map_err(|error| format!("open collection config failed: {error}"))?;
    let mut bytes = Vec::new();
    file.take(MAX_COLLECTION_CONFIG_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("read collection config failed: {error}"))?;
    if bytes.len() as u64 > MAX_COLLECTION_CONFIG_BYTES {
        return Err("collection config exceeds the 256 KiB limit".into());
    }
    let config: CollectionConfigFile = serde_json::from_slice(&bytes)
        .map_err(|error| format!("invalid collection config: {error}"))?;
    let base = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    let base = std::path::absolute(base)
        .map_err(|error| format!("resolve collection config directory failed: {error}"))?;
    validate_collection_config(config, base, select_follow_members)
}

fn validate_collection_config(
    mut config: CollectionConfigFile,
    base: PathBuf,
    select_follow_members: bool,
) -> Result<ValidatedCollectionConfig, String> {
    if !matches!(config.version, 1 | 2) {
        return Err("unsupported collection config version".into());
    }
    if config.host.is_some() && config.version != 2 {
        return Err("Managed Host capture requires collection config v2".into());
    }
    let host_capture = config
        .host
        .take()
        .map(host_cli::HostCaptureConfig::validate)
        .transpose()?;
    let needs_native_adapters = config.follow.is_some() || !config.sources.is_empty();
    if config.follow.is_some() && (config.version != 2 || !config.sources.is_empty()) {
        return Err(
            "follow discovery requires collection config v2 without explicit sources".into(),
        );
    }
    if config.follow.is_none()
        && ((!needs_native_adapters && host_capture.is_none())
            || config.sources.len() + usize::from(host_capture.is_some()) > MAX_CONFIGURED_SOURCES)
    {
        return Err(format!(
            "collection config must define 1 to {MAX_CONFIGURED_SOURCES} sources"
        ));
    }

    let resolve = |value: PathBuf| {
        if value.is_absolute() {
            value
        } else {
            base.join(value)
        }
    };
    if config.plugin_host.as_os_str().is_empty() {
        if needs_native_adapters {
            return Err("plugin host path must not be empty".into());
        }
    } else {
        config.plugin_host = resolve(config.plugin_host);
        if !valid_config_path(&config.plugin_host) || !config.plugin_host.is_absolute() {
            return Err(
                "plugin host path must be nonempty, bounded, and absolute after resolution".into(),
            );
        }
    }

    let catalog = match (config.version, config.plugin_catalog.take()) {
        (1, None) => BTreeMap::new(),
        (1, Some(_)) => {
            return Err("collection config v1 cannot declare a plugin catalog".into());
        }
        (2, Some(catalog_path)) => {
            let catalog_path = resolve(catalog_path);
            load_adapter_catalog(&catalog_path)?
        }
        (2, None) => {
            if needs_native_adapters {
                return Err("collection config v2 requires plugin_catalog".into());
            }
            BTreeMap::new()
        }
        _ => unreachable!("collection config version was validated"),
    };

    let roster_formats = catalog
        .iter()
        .filter_map(|(id, adapter)| Some((id.clone(), adapter.roster_format.clone()?)))
        .collect();
    let provider_display_names = catalog
        .iter()
        .filter_map(|(id, adapter)| Some((id.clone(), adapter.display_name.clone()?)))
        .collect();
    let (sources, follow, native_scope) = match config.follow {
        Some(mut selection) => {
            selection.validate_catalog_targets(&catalog)?;
            if !(1..=discovery::MAX_SESSIONS_PER_HARNESS).contains(&selection.sessions_per_harness)
                || selection.roots().any(|root| !valid_config_path(root))
            {
                return Err("invalid follow discovery roots or session limit".into());
            }
            selection.resolve_paths(resolve);
            if selection
                .roots()
                .any(|root| !root.is_absolute() || !valid_config_path(root))
            {
                return Err("follow discovery roots must resolve to bounded absolute paths".into());
            }
            for plugin in selection.plugins() {
                if !catalog.contains_key(&plugin) {
                    return Err(format!(
                        "follow discovery requires plugin {plugin} in the catalog"
                    ));
                }
            }
            let mut follow = FollowSources {
                selection,
                catalog,
                base,
                schedule: discovery::FollowSchedule::default(),
                capacity: MAX_CONFIGURED_SOURCES - usize::from(host_capture.is_some()),
                coverage: discovery::DiscoveryCoverage::default(),
            };
            let sources = if select_follow_members {
                follow.resolve()?
            } else {
                Vec::new()
            };
            (sources, Some(follow), None)
        }
        None => (
            resolve_collection_sources(config.sources, config.version, &catalog, &base)?,
            None,
            if select_follow_members && catalog.values().any(|adapter| adapter.discovery.is_some())
            {
                Some(discovery::FollowDiscovery::from_catalog(
                    &catalog,
                    discovery::DEFAULT_SESSIONS_PER_HARNESS,
                )?)
            } else {
                None
            },
        ),
    };
    if let Some(host) = &host_capture
        && sources
            .iter()
            .any(|source| source.source_id == host.source.as_str())
    {
        return Err("Managed Host capture source ID duplicates a native adapter source".into());
    }
    Ok(ValidatedCollectionConfig {
        plugin_host: config.plugin_host,
        sources,
        follow,
        native_scope,
        host_capture,
        provider_display_names,
        roster_formats,
    })
}

fn resolve_collection_sources(
    inputs: Vec<CollectionSourceInput>,
    version: u32,
    catalog: &BTreeMap<String, ValidatedAdapter>,
    base: &std::path::Path,
) -> Result<Vec<ConfiguredSource>, String> {
    let resolve = |value: PathBuf| {
        if value.is_absolute() {
            value
        } else {
            base.join(value)
        }
    };
    let mut sources = Vec::with_capacity(inputs.len());
    let mut seen_source_ids = BTreeSet::new();
    let mut seen_collection_targets = BTreeSet::new();
    for mut source in inputs {
        ExtensionId::parse(source.source_id.clone())
            .map_err(|error| format!("invalid source ID: {error}"))?;
        ExtensionId::parse(source.plugin_id.clone())
            .map_err(|_| "invalid plugin ID in collection config".to_owned())?;
        if !seen_source_ids.insert(source.source_id.clone()) {
            return Err(format!("duplicate source ID: {}", source.source_id));
        }
        let (adapter, artifact_sha256, features, observation_format) = match version {
            1 => {
                if catalog.contains_key(&source.plugin_id) {
                    return Err("collection config v1 cannot select catalog plugins".into());
                }
                let adapter = source
                    .adapter
                    .take()
                    .ok_or_else(|| "collection config v1 source requires adapter".to_owned())?;
                if adapter.as_os_str().is_empty() {
                    return Err("adapter and source-root paths must not be empty".into());
                }
                (resolve(adapter), None, None, ObservationFormat::default())
            }
            2 => {
                if source.adapter.is_some() {
                    return Err(
                        "collection config v2 sources select adapters by plugin_id only".into(),
                    );
                }
                let plugin = catalog.get(&source.plugin_id).ok_or_else(|| {
                    format!(
                        "plugin ID is not present in the selected catalog: {}",
                        source.plugin_id
                    )
                })?;
                (
                    plugin.adapter.clone(),
                    Some(plugin.sha256.clone()),
                    Some(plugin.features.clone()),
                    plugin.observation_format,
                )
            }
            _ => unreachable!("collection config version was validated"),
        };
        if source.source_root.as_os_str().is_empty() {
            return Err("adapter and source-root paths must not be empty".into());
        }
        source.source_root = resolve(std::mem::take(&mut source.source_root));
        if !valid_config_path(&adapter)
            || !valid_config_path(&source.source_root)
            || !adapter.is_absolute()
            || !source.source_root.is_absolute()
        {
            return Err(
                "adapter and source-root paths must be nonempty, bounded, and absolute after resolution"
                    .into(),
            );
        }
        let target_identity = (
            normalized_path_identity(&adapter),
            normalized_path_identity(&source.source_root),
        );
        if !seen_collection_targets.insert(target_identity) {
            return Err("the same adapter and source-root pair cannot be configured twice".into());
        }
        sources.push(ConfiguredSource {
            plugin_id: source.plugin_id,
            adapter,
            source_root: source.source_root,
            source_id: source.source_id,
            artifact_sha256,
            features,
            observation_format,
        });
    }
    Ok(sources)
}

fn load_adapter_catalog(
    path: &std::path::Path,
) -> Result<BTreeMap<String, ValidatedAdapter>, String> {
    let file = File::open(path).map_err(|_| "cannot open plugin catalog".to_owned())?;
    decode_adapter_catalog(file, path, false)
}

fn decode_adapter_catalog(
    file: File,
    path: &std::path::Path,
    allow_empty: bool,
) -> Result<BTreeMap<String, ValidatedAdapter>, String> {
    let metadata = file
        .metadata()
        .map_err(|_| "cannot inspect plugin catalog".to_owned())?;
    if !metadata.is_file() {
        return Err("plugin catalog must be a regular file".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_PLUGIN_CATALOG_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "cannot read plugin catalog".to_owned())?;
    if bytes.len() as u64 > MAX_PLUGIN_CATALOG_BYTES {
        return Err("plugin catalog exceeds the 64 KiB limit".into());
    }
    let catalog: AdapterCatalogFile =
        serde_json::from_slice(&bytes).map_err(|_| "plugin catalog is invalid JSON".to_owned())?;
    if catalog.version != 1
        || (!allow_empty && catalog.plugins.is_empty())
        || catalog.plugins.len() > 64
    {
        return Err("unsupported or empty plugin catalog".into());
    }
    let base = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    let base = if base.is_absolute() {
        base.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|_| "cannot resolve plugin catalog directory".to_owned())?
            .join(base)
    };
    let mut plugins = BTreeMap::new();
    for mut plugin in catalog.plugins {
        ExtensionId::parse(plugin.plugin_id.clone())
            .map_err(|_| "plugin catalog contains an invalid plugin ID".to_owned())?;
        if plugin
            .display_name
            .as_deref()
            .is_some_and(|name| !valid_provider_display_name(name))
        {
            return Err(format!("invalid display_name for {}", plugin.plugin_id));
        }
        if plugin
            .roster_format
            .as_deref()
            .is_some_and(|id| !valid_plugin_feature(id))
        {
            return Err(format!("invalid roster_format for {}", plugin.plugin_id));
        }
        if plugin.protocol != 1 {
            return Err(format!(
                "unsupported plugin protocol for {}",
                plugin.plugin_id
            ));
        }
        let observation_format = plugin
            .observation_format
            .parse()
            .map_err(|_| format!("unsupported observation format for {}", plugin.plugin_id))?;
        if let Some(discovery) = &plugin.discovery {
            discovery.validate()?;
        }
        if plugin.sha256.len() != 64
            || !plugin
                .sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(format!("invalid SHA-256 for {}", plugin.plugin_id));
        }
        if plugin.features.is_empty()
            || plugin.features.len() > 64
            || plugin
                .features
                .iter()
                .any(|feature| !valid_plugin_feature(feature))
            || plugin.features.iter().collect::<BTreeSet<_>>().len() != plugin.features.len()
            || !plugin
                .features
                .iter()
                .any(|feature| feature == "source-adapter/1")
            || !plugin
                .features
                .iter()
                .any(|feature| feature == "configured-root/1")
        {
            return Err(format!(
                "invalid source adapter features for {}",
                plugin.plugin_id
            ));
        }
        if !plugin.adapter.is_absolute() {
            plugin.adapter = base.join(plugin.adapter);
        }
        if !valid_config_path(&plugin.adapter) || !plugin.adapter.is_absolute() {
            return Err(format!("invalid adapter path for {}", plugin.plugin_id));
        }
        plugin.adapter = std::fs::canonicalize(&plugin.adapter)
            .map_err(|_| format!("adapter artifact is unavailable for {}", plugin.plugin_id))?;
        agenturm_runtime::verify_artifact_sha256(&plugin.adapter, &plugin.sha256)
            .map_err(|_| format!("adapter artifact hash mismatch for {}", plugin.plugin_id))?;
        let adapter = ValidatedAdapter {
            adapter: plugin.adapter,
            display_name: plugin.display_name,
            roster_format: plugin.roster_format,
            sha256: plugin.sha256,
            features: plugin.features,
            observation_format,
            discovery: plugin.discovery,
        };
        if plugins.insert(plugin.plugin_id, adapter).is_some() {
            return Err("plugin catalog contains duplicate plugin IDs".into());
        }
    }
    Ok(plugins)
}

fn valid_provider_display_name(value: &str) -> bool {
    const MAX_BYTES: usize = 128;
    !value.trim().is_empty()
        && value.len() <= MAX_BYTES
        && !value.chars().any(|ch| {
            ch.is_control()
                || matches!(
                    ch,
                    '\u{00ad}' | '\u{061c}' | '\u{200b}'..='\u{200f}'
                    | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
                )
        })
}

fn valid_config_path(path: &std::path::Path) -> bool {
    !path.as_os_str().is_empty() && path.to_string_lossy().len() <= 4_096
}

fn valid_plugin_feature(value: &str) -> bool {
    let Some((name, version)) = value.split_once('/') else {
        return false;
    };
    !name.is_empty()
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b".-".contains(&byte))
        && !version.is_empty()
        && version.bytes().all(|byte| byte.is_ascii_digit())
        && !version.starts_with('0')
}

fn normalized_path_identity(path: &std::path::Path) -> PathBuf {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return canonical;
    }
    lexical_normalize_path(path)
}

fn lexical_normalize_path(path: &std::path::Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Prefix(_) | std::path::Component::RootDir => {
                normalized.push(component.as_os_str());
            }
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !normalized.pop() {
                    normalized.push(component.as_os_str());
                }
            }
            std::path::Component::Normal(part) => normalized.push(part),
        }
    }
    normalized
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn canonicalize_with_missing_suffix(path: &std::path::Path) -> Result<PathBuf, String> {
    let mut cursor = path.to_path_buf();
    let mut missing_suffix = Vec::new();
    let mut followed_symlinks = BTreeSet::new();
    loop {
        match std::fs::canonicalize(&cursor) {
            Ok(mut resolved) => {
                for component in missing_suffix.iter().rev() {
                    resolved.push(component);
                }
                return Ok(lexical_normalize_path(&resolved));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match std::fs::symlink_metadata(&cursor) {
                    Ok(metadata) if metadata.file_type().is_symlink() => {
                        let link = lexical_normalize_path(&cursor);
                        if !followed_symlinks.insert(link.clone()) {
                            return Err(format!(
                                "cannot resolve cyclic symlink in path identity for {}",
                                path.display()
                            ));
                        }
                        let target = std::fs::read_link(&cursor).map_err(|error| {
                            format!("cannot resolve symlink {}: {error}", cursor.display())
                        })?;
                        cursor = if target.is_absolute() {
                            target
                        } else {
                            cursor
                                .parent()
                                .ok_or_else(|| {
                                    format!("cannot resolve symlink {}", cursor.display())
                                })?
                                .join(target)
                        };
                        cursor = lexical_normalize_path(&cursor);
                        continue;
                    }
                    Ok(_) => {}
                    Err(metadata_error)
                        if metadata_error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(metadata_error) => {
                        return Err(format!(
                            "cannot inspect path identity for {}: {metadata_error}",
                            cursor.display()
                        ));
                    }
                }
                let component = cursor.file_name().ok_or_else(|| {
                    format!("cannot resolve path identity for {}", path.display())
                })?;
                missing_suffix.push(component.to_os_string());
                cursor = cursor
                    .parent()
                    .ok_or_else(|| format!("cannot resolve path identity for {}", path.display()))?
                    .to_path_buf();
            }
            Err(error) => {
                return Err(format!(
                    "cannot resolve path identity for {}: {error}",
                    path.display()
                ));
            }
        }
    }
}

#[derive(Debug)]
struct ValidatedCollectionConfig {
    provider_display_names: BTreeMap<String, Box<str>>,
    roster_formats: BTreeMap<String, Box<str>>,
    plugin_host: PathBuf,
    sources: Vec<ConfiguredSource>,
    follow: Option<FollowSources>,
    native_scope: Option<discovery::FollowDiscovery>,
    host_capture: Option<host_cli::HostCaptureSchedule>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn content_provider_registry_for_plugins<'a>(
    plugin_ids: impl IntoIterator<Item = &'a str>,
) -> agenturm_content::ContentProviderRegistry {
    let mut registry = agenturm_content::ContentProviderRegistry::bundled();
    for plugin_id in plugin_ids {
        if registry.provider(plugin_id).is_some() {
            continue;
        }
        if let Ok(plugin_id) = ExtensionId::parse(plugin_id) {
            let _ = registry.register(agenturm_content::ContentProviderDescriptor::new(
                plugin_id,
                agenturm_content::ContentProviderContract::Generic,
            ));
        }
    }
    registry
}

fn overview_action_from_brief(
    action: crate::session_evidence::decision_brief::BriefAction,
) -> agenturm_ui::OverviewAction {
    use crate::session_evidence::decision_brief::{BriefActionLocality, BriefTargetKind};
    use agenturm_ui::{
        OverviewAction, OverviewActionLocality, OverviewActionTarget, OverviewActionTargetKind,
    };
    let kind = match action.target.kind {
        BriefTargetKind::Incident => OverviewActionTargetKind::Incident,
        BriefTargetKind::Request => OverviewActionTargetKind::Request,
        BriefTargetKind::Operation => OverviewActionTargetKind::Operation,
        BriefTargetKind::Check => OverviewActionTargetKind::Check,
        BriefTargetKind::Change => OverviewActionTargetKind::Change,
        BriefTargetKind::Outcome => OverviewActionTargetKind::Outcome,
    };
    let locality = match action.locality {
        BriefActionLocality::LocalMetadata => OverviewActionLocality::LocalMetadata,
        BriefActionLocality::PrivateLocal => OverviewActionLocality::PrivateLocal,
        BriefActionLocality::DeniedLocal => OverviewActionLocality::DeniedLocal,
    };
    OverviewAction {
        key: action.key,
        label: action.label,
        target: OverviewActionTarget {
            kind,
            source_id: action.target.source_id,
            session_id: action.target.session_id,
            worker_id: action.target.worker_id,
            turn_id: action.target.turn_id,
            operation_id: action.target.operation_id,
            event_id: action.target.event_id,
            revision: action.target.revision,
            snapshot_id: action.target.snapshot_id,
            observed_at_unix_ns: action.target.observed_at_unix_ns,
            occurrence: action.target.occurrence,
            operation_label: action.target.operation_label,
            cause_label: action.target.cause_label,
        },
        locality,
        local_reason: action.local_reason,
    }
}

impl ValidatedCollectionConfig {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn content_provider_registry(&self) -> agenturm_content::ContentProviderRegistry {
        let explicit = self.sources.iter().map(|source| source.plugin_id.as_str());
        let catalog = self
            .follow
            .iter()
            .flat_map(|follow| follow.catalog.keys().map(String::as_str));
        content_provider_registry_for_plugins(explicit.chain(catalog))
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn content_source(
        &self,
        source_id: &ExtensionId,
    ) -> Result<agenturm_content::ResolvedSource, String> {
        if let Some(source) = self
            .sources
            .iter()
            .find(|source| source.source_id == source_id.as_str())
        {
            return Ok(agenturm_content::ResolvedSource {
                source_id: source.source_id.clone(),
                plugin_id: source.plugin_id.clone(),
                plugin_host: self.plugin_host.clone(),
                adapter: source.adapter.clone(),
                artifact_sha256: source.artifact_sha256.clone(),
                features: source.features.clone(),
                source_root: source.source_root.clone(),
            });
        }

        let follow = self
            .follow
            .as_ref()
            .ok_or("Content source is absent from the collection configuration")?;
        follow.content_source(&self.plugin_host, source_id)
    }
}

#[derive(Debug)]
struct FollowSources {
    selection: discovery::FollowDiscovery,
    catalog: BTreeMap<String, ValidatedAdapter>,
    base: PathBuf,
    schedule: discovery::FollowSchedule,
    capacity: usize,
    coverage: discovery::DiscoveryCoverage,
}

impl FollowSources {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn content_source(
        &self,
        plugin_host: &std::path::Path,
        source_id: &ExtensionId,
    ) -> Result<agenturm_content::ResolvedSource, String> {
        let wanted = BTreeSet::from([source_id.as_str().to_owned()]);
        let source = self
            .selection
            .authorize_retained_sources(&wanted)?
            .into_iter()
            .find(|source| source.source_id == source_id.as_str())
            .ok_or("Retained content source is not present under configured roots")?;
        let adapter = self
            .catalog
            .get(&source.plugin_id)
            .ok_or("Retained content source has no pinned adapter")?;
        Ok(agenturm_content::ResolvedSource {
            source_id: source.source_id,
            plugin_id: source.plugin_id,
            plugin_host: plugin_host.to_owned(),
            adapter: adapter.adapter.clone(),
            artifact_sha256: Some(adapter.sha256.clone()),
            features: Some(adapter.features.clone()),
            source_root: source.source_root,
        })
    }

    fn resolve(&mut self) -> Result<Vec<ConfiguredSource>, String> {
        let (inputs, coverage) = self
            .selection
            .follow_sources(&mut self.schedule, self.capacity)?;
        let sources = resolve_collection_sources(inputs, 2, &self.catalog, &self.base)?;
        self.coverage = coverage;
        Ok(sources)
    }
}

pub fn execute_ingest(options: &IngestOptions) -> Result<String, String> {
    if options
        .source_root
        .extension()
        .is_some_and(|ext| ext == "jsonl")
        && let Some(root) = options
            .plugin_host
            .parent()
            .and_then(std::path::Path::parent)
    {
        let catalog = root.join("agenturm-plugins.json");
        if catalog.is_file()
            && !discovery::FollowDiscovery::from_catalog(
                &load_adapter_catalog(&catalog)?,
                discovery::DEFAULT_SESSIONS_PER_HARNESS,
            )?
            .allows_native_transcript(&options.plugin_id, &options.source_root)?
        {
            return Err("Transcript is outside the runtime's recent backfill scope".into());
        }
    }
    let source_id = ExtensionId::parse(options.source_id.clone())
        .map_err(|error| format!("invalid source ID: {error}"))?;
    let config = ProcessConfig::new(
        options.plugin_host.clone(),
        options.adapter.clone(),
        options.source_root.clone(),
        options.source_id.clone(),
        options.plugin_id.clone(),
    );
    let source = ProcessSource::spawn(config).map_err(|error| error.to_string())?;
    let mut store = Store::open_collector(&options.db)
        .map_err(|error| format!("open store failed: {error}"))?;
    let mut kernel = Kernel::new();
    kernel
        .register_source_adapter(source_id.clone(), source)
        .map_err(|error| format!("register source adapter failed: {error}"))?;
    let snapshot = kernel.refresh_with_store(&mut store);
    if let Some(failure) = snapshot.failures.first() {
        if failure.stage == agenturm_kernel::ExtensionStage::AdmissionRead
            && snapshot
                .admissions
                .get(&source_id)
                .is_some_and(|status| status.source_ack_sent)
        {
            return Err(format!(
                "source ACK was sent after durable admission, but refreshing stored history failed; retrying the read is safe: {}",
                failure.message
            ));
        }
        return Err(
            if failure.stage == agenturm_kernel::ExtensionStage::AdmissionAck {
                format!(
                    "observations were committed durably, but source ACK failed; retry is safe: {}",
                    failure.message
                )
            } else {
                format!("{:?}: {}", failure.stage, failure.message)
            },
        );
    }
    let status = snapshot
        .admissions
        .get(&source_id)
        .ok_or_else(|| "kernel did not return a source admission result".to_owned())?;
    let summary = if status.replay {
        "Batch was already committed".into()
    } else {
        format!("Committed {} observation(s)", status.inserted)
    };
    Ok(format!(
        "{summary}; source ACK sent. Skipped {} validated fact(s) without a stored projection.\n",
        status.skipped_unprojected_facts
    ))
}

pub fn render(command: Command) -> String {
    match command {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        Command::RemoteReview(_) => String::new(),
        #[cfg(target_os = "linux")]
        Command::LegacyReview(_) => String::new(),
        Command::Help => concat!(
            "Agenturm · Rust application (early composition shell)\n",
            "\n",
            "Usage: agenturm [--help|--version|status]\n",
            "       agenturm adapter install --manifest <local-json> --sha256 <digest> --root <private-directory> [--replace-sha256 <current>]\n",
            "       agenturm adapter list --root <private-directory> [--json]\n",
            "       agenturm adapter show --root <private-directory> --plugin-id <id> [--json]\n",
            "       agenturm adapter remove --root <private-directory> --plugin-id <id> --sha256 <current> [--json]\n",
            "       agenturm broker <collect|query|review|cockpit|task|grant|content|backup|integrity|prune> --broker-config <json> [command options]\n",
            "       agenturm broker serve-history --broker-config <json> --listen <loopback-IP:port> --token-file <path> [--include-host]\n",
            "       agenturm cockpit [--new-window] [--db <path> [--extension-catalog <json-path> --extension <plugin-id> ...]]\n",
            "       agenturm cockpit --once [--db <path>] [--json] [--limit <1..256>]\n",
            "       agenturm cockpit --endpoint http://<loopback-IP:port> --token-file <path> [--receiver-protocol python-v0.2.8] [--new-window | --once [--json]]\n",
            "       agenturm broker cockpit --broker-config <json> [--new-window]\n",
            "       agenturm inspect --db <path> [--extension-catalog <json-path> --extension <plugin-id> ...]\n",
            "       agenturm query --db <path> [--harness-id <id>] [--session-id <id>] [--limit <1..16384>] [--snapshot-id <id>] [--before-timestamp-ns <ns> --before-harness-id <id> --before-event-id <id> --before-revision <n>]\n",
            "       agenturm review --db <path> --harness-id <id> --session-id <id> (--turn-id <id> | --turn-of-trace <trace-id> --trace-source-id <id>) [--worker-id <id>] [--linked-traces] [--format text|json|markdown|html] [--output <new-directory>] [query paging options]\n",
            "       agenturm review --db <path> --trace-id <id> --trace-source-id otlp.<id> --session-id <id> [--worker-id <id>] [Review paging/output options]\n",
            "       agenturm review --endpoint http://<loopback-IP:port> --token-file <path> [exact Review scope/paging/output options]\n",
            "       agenturm investigate <instruction|path|command|source> <query> [options]\n",
            "       agenturm investigate failures [--source-id <id>] [--session-id <id>] [options]\n",
            "       agenturm backup --db <path> --output <new-path>\n",
            "       agenturm backup --db <path> --bundle <new-directory> [--compact-v4]\n",
            "       agenturm restore --bundle <directory> --output <new-directory> [--compact-v4]\n",
            "       agenturm prune --db <path> --before-unix-ns <ns>\n",
            "       agenturm storage status [--db <path>] [--json]\n",
            "       agenturm storage configure [--profile lightweight|balanced|observatory] [--max-size-mib N] [--db <path>] [--json]\n",
            "       agenturm storage cleanup --init-protection --db <path> [--json]\n",
            "       agenturm storage cleanup --dry-run [--use-saved] [--db <path>] [--json]\n",
            "       agenturm storage cleanup --apply --use-saved --preview <token> --db <path> [--json]\n",
            "       agenturm storage compact [--if-over-budget] [--dry-run] [--db <path>] [--json]\n",
            "Native backfill follows the latest 10 sessions per runtime updated within 48 hours.\n",
            "Activity reports progress. History keeps retained evidence indefinitely.\n",
            "       agenturm retention <status|set|disable|run> --db <path> [--max-age-days <days>]\n",
            "       agenturm content <grant|revoke|list|preview> [options]\n",
            "       agenturm serve-traces --listen <loopback-IP:port> --db <path> --source-id otlp.<id> [--payload-scope <standalone|harness-id> --token-file <path>]\n",
            "       agenturm run --db <path> [--source-id otlp.<id>] [--payload-scope <standalone|harness-id>] -- <program> [args...]\n",
            "       agenturm run --endpoint http://<loopback-IP:port> --token-file <path> -- <program> [args...]\n",
            "       agenturm trace-payload <binding|grant|revoke|snapshot|preview> [options]\n",
            "       agenturm log-text <binding|grant|revoke|snapshot|preview> [options]\n",
            "       agenturm eval-detail <binding|grant|revoke|preview> [options]\n",
            "       agenturm import-traces --file <otlp-json-path|-> --db <path> --source-id otlp.<id>\n",
            "       agenturm watch-jsonl --file <span-jsonl-path> --db <path> --source-id otlp.<id> [--session-id <id>] [--interval-ms <100..60000>] [payload options]\n",
            "       agenturm import-jsonl --file <span-jsonl-path|-> --db <path> --source-id otlp.<id> [--session-id <id>] [--payload-scope <standalone|harness-id> [--payload-format agent-harness]]\n",
            "       agenturm import-evals --file <results.json|-> --db <path> --source-id otlp.<id> [--include-detail]\n",
            "       agenturm evals --db <path> --source-id otlp.<id> [--trace-id <id> [--history [--before-revision <n>]] | --summary [--after-trace-id <id>]] [--limit <1..256>] [--json]\n",
            "       agenturm evals --list --db <path> --source-id otlp.<id> [--source-id otlp.<id> ...] [--json]\n",
            "       agenturm attention status --db <path>\n",
            "       agenturm attention watch --db <path> [--once | --max-polls <1..10000>] [--interval-ms <100..60000>]\n",
            "       agenturm attention <status|watch> --endpoint http://<loopback-IP:port> --token-file <path> [--receiver-protocol python-v0.2.8] [watch options]\n",
            "       Python receiver mode reads bounded live metadata with no private views or saved Review evidence.\n",
            "       agenturm host record --db <path> --source-id host.<label> [--watch [--interval-ms <1000..60000>]]\n",
            "       agenturm host history --db <path> [--source-id host.<label>] [--limit <1..64>] [--before <position-json>]\n",
            "       agenturm task <list|add|show|complete|reopen|link|unlink|handoffs|export> [options]\n",
            "       agenturm discover [--follow] [--sessions-per-harness <1..8>]\n",
            "       agenturm doctor [--json] [--db <path>] [--config <json-path>]\n",
            "       agenturm collect --config <json-path> --db <path>\n",
            "       agenturm collect --config <json-path> --db <path> --watch [--interval-ms <100..60000>]\n",
            "       agenturm capture-diagnostics --db <path> [--json] [--limit <1..16384>]\n",
            "       agenturm ingest-usage --plugin-id <id> --plugin-host <absolute-path> --adapter <absolute-path> --source-root <absolute-path> --db <path> --source-id <id>\n",
            "       agenturm ingest-codex-usage --plugin-host <absolute-path> --adapter <absolute-path> --source-root <absolute-path> --db <path> --source-id <id>\n",
            "\n",
            "This explicit projection stores token counters and skips other supported facts.\n",
            "Run `agenturm` in a terminal to discover sessions and open the cockpit.\n",
            "On Linux and macOS, the default cockpit loads selected IDs from the enabled array in agenturm-rust/extensions.json under your configuration directory.\n",
            "Use `backup --bundle` to include saved tasks, handoffs, and reviews. Open history.sqlite in the restored directory.\n",
            "Collection config is versioned JSON; relative executable and source paths resolve beside the config.\n",
            "On Linux (systemd) and macOS (launchd), install the managed foreground collector with `agenturm service install`.\n",
        )
        .into(),
        Command::Version => format!("agenturm {}\n", env!("CARGO_PKG_VERSION")),
        Command::Status => format!(
            concat!(
                "Agenturm Rust kernel: ready\n",
                "Registered harnesses: 0\n",
                "Registered capabilities: 0\n",
                "Registered UI contributions: 0\n",
                "Production storage service: not connected (no separate storage identity)\n",
                "Registered-plugin observation decoder: available\n",
                "Configured multi-source collection: one-shot and foreground watch available\n",
                "{}"
            ),
            SERVICE_STATUS_LINE
        ),
        Command::Storage(_) => String::new(),
        Command::Backup { .. }
        | Command::BackupWorkspace { .. }
        | Command::RestoreWorkspace { .. }
        | Command::Prune { .. }
        | Command::Retention(_)
        | Command::Summary(_)
        | Command::Host(_)
        | Command::Content(_)
        | Command::EvalDetail(_)
        | Command::TracePayload(_) => String::new(),
        Command::Discover { .. } | Command::Cockpit { .. } | Command::Doctor(_) => String::new(),
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        Command::RemoteCockpit(_) => String::new(),
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        Command::Window(_) => String::new(),
        Command::Inspect(_) => String::new(),
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        Command::Broker(_) => String::new(),
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        Command::InstallAdapter(_) => String::new(),
        Command::Query(_) | Command::Review { .. } | Command::Attention(_) | Command::Task(_) | Command::Investigate(_) => {
            String::new()
        }
        Command::Ingest(_) | Command::ImportTraces(_) | Command::ImportJsonl(_) | Command::WatchJsonl(_) | Command::Evals(_) | Command::ServeTraces(_) | Command::Run(_) => String::new(),
        Command::Collect(_) | Command::CaptureDiagnostics(_) => String::new(),
        Command::Service(_) => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_display_names_are_bounded_printable_text() {
        assert!(valid_provider_display_name("Independent Reader"));
        assert!(valid_provider_display_name("Lecteur indépendant"));
        assert!(valid_provider_display_name(&"é".repeat(64)));
        assert!(!valid_provider_display_name(&"é".repeat(65)));
        for invalid in [
            "",
            "  ",
            "Reader\nName",
            "Reader\x1b[0m",
            "Reader\u{202e}Name",
            "\u{200b}",
        ] {
            assert!(!valid_provider_display_name(invalid), "{invalid:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn roster_file_binding_attaches_and_clears_catalog_proof() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "agenturm-roster-file-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir(&directory).unwrap();
        let db = directory.join("history.sqlite");
        let mut store = Store::open_collector(&db).unwrap();
        let page = query_roster_page(&store, None).unwrap();
        let catalog = basic_session_catalog(&store, &page);
        let opened = roster_refresh::database_stamp(&db).unwrap();
        let binding = roster_refresh::database_stamp(&db)
            .and_then(roster_refresh::DatabaseStamp::history_file_binding);
        assert!(binding.is_some());

        let response = bind_roster_file(
            WorkspaceResponse::Sessions(catalog.clone()),
            &db,
            Some(opened),
        );
        let WorkspaceResponse::Sessions(bound) = response else {
            panic!("expected roster response");
        };
        assert_eq!(bound.local_history_file, binding);

        let source = ExtensionId::parse("harness.fixture").unwrap();
        ObservationStore::commit(
            &mut store,
            source.as_str(),
            None,
            "changed",
            &[Observation {
                harness_id: source.clone(),
                event_id: "changed".into(),
                revision: 0,
                identity: agenturm_kernel::ObservationIdentity::session("changed"),
                observed_at_unix_ns: 10,
                kind: ObservationKind::Activity {
                    category: "session_discovered".into(),
                },
            }],
        )
        .unwrap();
        drop(store);
        let response = bind_roster_file(
            WorkspaceResponse::Sessions(catalog.clone()),
            &db,
            Some(opened),
        );
        let WorkspaceResponse::Sessions(stale) = response else {
            panic!("expected roster response");
        };
        assert_eq!(stale.local_history_file, None);

        let response = bind_roster_file(WorkspaceResponse::Sessions(catalog), &db, None);
        let WorkspaceResponse::Sessions(unbound) = response else {
            panic!("expected roster response");
        };
        assert_eq!(unbound.local_history_file, None);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn legacy_archive_roster_binding_rejects_in_place_and_atomic_replacement() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "agenturm-legacy-roster-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir(&directory).unwrap();
        let db = directory.join("history.sqlite");
        let source = ExtensionId::parse("harness.codex").unwrap();
        let mut identity = agenturm_kernel::ObservationIdentity::session("legacy-session");
        identity.turn_id = Some("turn".into());
        identity.operation_id = Some("call".into());
        let row = Observation {
            harness_id: source.clone(),
            event_id: "codex:legacy-session:turn:call:tool".into(),
            identity,
            revision: 0,
            observed_at_unix_ns: 100,
            kind: ObservationKind::Tool {
                category: "shell".into(),
                result: "failed".into(),
                operation: None,
            },
        };
        let mut writer = Store::open_collector(&db).unwrap();
        ObservationStore::commit(
            &mut writer,
            source.as_str(),
            None,
            "receipt",
            std::slice::from_ref(&row),
        )
        .unwrap();
        drop(writer);
        rusqlite::Connection::open(&db)
            .unwrap()
            .execute(
                "DELETE FROM agenturm_store_meta WHERE key = 'history_identity'",
                [],
            )
            .unwrap();

        let store = Store::open_read_only(&db).unwrap();
        assert!(Store::history_identity(&store).is_err());
        let mut catalog = load_session_catalog(&store, &db, None).unwrap();
        assert_eq!(catalog.sessions.len(), 1);
        assert!(catalog.sessions[0].history_identity.is_none());
        assert!(catalog.sessions[0].snapshot_id.incarnation().is_none());
        let opened = roster_refresh::database_stamp(&db).unwrap();
        let WorkspaceResponse::Sessions(bound_catalog) =
            bind_roster_file(WorkspaceResponse::Sessions(catalog), &db, Some(opened))
        else {
            panic!("expected roster response");
        };
        catalog = bound_catalog;
        let local_file = catalog.local_history_file.expect("legacy file proof");
        assert_eq!(
            Some(local_file),
            roster_refresh::database_stamp(&db)
                .and_then(roster_refresh::DatabaseStamp::history_file_binding)
        );
        let selected = &catalog.sessions[0];
        let request = agenturm_ui::InvestigationRead {
            kind: agenturm_ui::InvestigationKind::Failures,
            query: String::new(),
            owner: Some(agenturm_ui::WorkAnchor::from(selected)),
            history_identity: None,
            snapshot_id: Some(selected.snapshot_id),
            cursor: None,
            selected_history: Some(agenturm_ui::SelectedHistory {
                local_file: Some(local_file),
            }),
        };
        assert!(matches!(
            crate::investigate_cli::cockpit::failures(&request, &store, &db),
            Ok(agenturm_ui::WorkResult::Investigation(_))
        ));

        let replacement = directory.join("replacement.sqlite");
        std::fs::copy(&db, &replacement).unwrap();
        let inode = {
            use std::os::unix::fs::MetadataExt;
            std::fs::metadata(&db).unwrap().ino()
        };
        std::fs::copy(&replacement, &db).unwrap();
        let mut changed = std::fs::OpenOptions::new().append(true).open(&db).unwrap();
        std::io::Write::write_all(&mut changed, b"x").unwrap();
        drop(changed);
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(std::fs::metadata(&db).unwrap().ino(), inode);
        }
        assert!(matches!(
            crate::investigate_cli::cockpit::failures(&request, &store, &db),
            Err(error) if error.contains("Selected history changed")
        ));
        std::fs::rename(&replacement, &db).unwrap();
        assert!(matches!(
            crate::investigate_cli::cockpit::failures(&request, &store, &db),
            Err(error) if error.contains("Selected history changed")
        ));
        drop(store);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn standalone_registered_provider_label_reaches_session_catalog() {
        use serde_json::json;
        use std::fs;

        let (Ok(host), Ok(adapter)) = (
            std::env::var("AGENTURM_RUNTIME_PLUGIN_HOST"),
            std::env::var("AGENTURM_RUNTIME_STANDALONE_ADAPTER"),
        ) else {
            eprintln!(
                "skipping standalone label test: set plugin host and standalone adapter paths"
            );
            return;
        };
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "agenturm-provider-label-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&root).unwrap();
        let config = root.join("sources.json");
        let catalog = root.join("plugins.json");
        let db = root.join("agenturm.sqlite");
        let hash = std::process::Command::new("sha256sum")
            .arg(&adapter)
            .output()
            .unwrap();
        assert!(hash.status.success());
        let digest = std::str::from_utf8(&hash.stdout)
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap();
        let plugin = "fixture.standalone-harness";
        let display_name = "Independent Reader";
        let mut registration = json!({
            "version": 1,
            "plugins": [{
                "plugin_id": plugin,
                "display_name": display_name,
                "adapter": adapter,
                "sha256": digest,
                "protocol": 1,
                "features": ["source-adapter/1", "configured-root/1"],
                "observation_format": "agenturm-observations/1",
            }],
        });
        fs::write(&catalog, serde_json::to_vec(&registration).unwrap()).unwrap();
        let sources = ["reader.fixture", "reader.fixture.other"].map(|source_id| {
            let path = root.join(source_id);
            fs::write(&path, "tokens=42\n").unwrap();
            json!({"plugin_id": plugin, "source_root": path, "source_id": source_id})
        });
        let mut collection = json!({
            "version": 2,
            "plugin_host": host,
            "plugin_catalog": "plugins.json",
            "sources": sources,
        });
        fs::write(&config, serde_json::to_vec(&collection).unwrap()).unwrap();
        let report = execute_collect(&ConfiguredCollectOptions {
            config: config.clone(),
            db: db.clone(),
            watch_interval: None,
        })
        .unwrap();
        assert!(!report.has_failures(), "{}", report.summary);

        let store = Store::open_read_only(&db).unwrap();
        let read_catalog = || {
            let authority = native_session_context::sources_from_config(&config).unwrap();
            load_session_catalog_with_sources(&store, &db, None, Some(&authority)).unwrap()
        };
        let registered = read_catalog();
        assert_eq!(registered.sessions.len(), 2);
        assert!(
            registered
                .sessions
                .iter()
                .all(|row| row.provider_label() == display_name)
        );

        // Retain the second source's history, but remove its catalog binding.
        collection["sources"].as_array_mut().unwrap().pop();
        fs::write(&config, serde_json::to_vec(&collection).unwrap()).unwrap();
        let labeled = read_catalog();
        assert_eq!(labeled.sessions.len(), 2);
        for row in &labeled.sessions {
            assert_eq!(row.session_id, "standalone-session");
            match row.harness_id.as_str() {
                "reader.fixture" => {
                    assert_eq!(row.provider_display_name.as_deref(), Some(display_name));
                    assert_eq!(row.provider_label(), display_name);
                }
                "reader.fixture.other" => assert!(row.provider_display_name.is_none()),
                other => panic!("unexpected source: {other}"),
            }
        }
        registration["plugins"][0]
            .as_object_mut()
            .unwrap()
            .remove("display_name");
        fs::write(&catalog, serde_json::to_vec(&registration).unwrap()).unwrap();
        let legacy = read_catalog();
        assert_eq!(legacy.sessions.len(), 2);
        assert!(
            legacy
                .sessions
                .iter()
                .all(|row| row.provider_display_name.is_none())
        );
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn roster_is_selectable_before_optional_source_metadata_is_resolved() {
        let mut store = Store::open(":memory:").unwrap();
        let source = ExtensionId::parse("harness.fixture").unwrap();
        ObservationStore::commit(
            &mut store,
            source.as_str(),
            None,
            "roster-fixture",
            &[Observation {
                harness_id: source.clone(),
                event_id: "session-start".into(),
                revision: 0,
                identity: agenturm_kernel::ObservationIdentity::session("selected"),
                observed_at_unix_ns: 10,
                kind: ObservationKind::Lifecycle {
                    state: "running".into(),
                    reason_code: None,
                },
            }],
        )
        .unwrap();
        let mut delivered = false;
        load_progressive_roster(
            &store,
            std::path::Path::new("unused.sqlite"),
            query_roster_page(&store, None).unwrap(),
            || None,
            || panic!("enrichment must not run after a reader cancels delivery"),
            &AtomicBool::new(false),
            &mut |response| {
                let WorkspaceResponse::Sessions(catalog) = response else {
                    panic!("expected selectable roster");
                };
                let [row] = catalog.sessions.as_slice() else {
                    panic!("expected one row");
                };
                assert_eq!(row.harness_id, source.as_str());
                assert_eq!(row.session_id, "selected");
                assert_eq!(row.state.as_deref(), Some("running"));
                assert_eq!(row.review_version.retained_observations, 1);
                assert!(!row.pending_status_known && !row.review_status_known);
                delivered = true;
                false
            },
        )
        .unwrap();
        assert!(delivered);
    }

    #[test]
    fn catalog_pins_native_pending_session_outside_newest_page_without_moving_cursor() {
        use agenturm_kernel::native_attention::{
            NativeAttentionCapture, NativeAttentionKind, NativeAttentionScope,
        };
        use agenturm_kernel::{ObservationIdentity, ObservationStore};

        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "agenturm-catalog-native-pin-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir(&dir).unwrap();
        let db = dir.join("history.sqlite");
        let mut store = Store::open_collector(&db).unwrap();
        let source = ExtensionId::parse("harness.codex").unwrap();
        let mut older = Observation {
            harness_id: source.clone(),
            event_id: "old-native-owner".into(),
            revision: 0,
            identity: ObservationIdentity::session("old-native-session"),
            observed_at_unix_ns: 1,
            kind: ObservationKind::Lifecycle {
                state: "paused".into(),
                reason_code: None,
            },
        };
        older.identity.turn_id = Some("native-turn".into());
        older.identity.worker_id = Some("native-worker".into());
        let mut newer = (0..199)
            .map(|index| Observation {
                harness_id: source.clone(),
                event_id: format!("new-session-{index}"),
                revision: 0,
                identity: ObservationIdentity::session(format!("new-session-{index}")),
                observed_at_unix_ns: 10 + index,
                kind: ObservationKind::Activity {
                    category: "tool".into(),
                },
            })
            .collect::<Vec<_>>();
        newer.push(older);
        ObservationStore::commit(&mut store, source.as_str(), None, "sessions", &newer).unwrap();
        let other_source = ExtensionId::parse("harness.other").unwrap();
        ObservationStore::commit(
            &mut store,
            other_source.as_str(),
            None,
            "same-session-id",
            &[Observation {
                harness_id: other_source.clone(),
                event_id: "different-native-owner".into(),
                revision: 0,
                identity: ObservationIdentity::session("old-native-session"),
                observed_at_unix_ns: 1000,
                kind: ObservationKind::Lifecycle {
                    state: "running".into(),
                    reason_code: None,
                },
            }],
        )
        .unwrap();

        let capture = NativeAttentionCapture {
            history_binding: store.history_identity().unwrap(),
            scope: NativeAttentionScope {
                source_id: source.as_str().into(),
                session_id: "old-native-session".into(),
                turn_id: "native-turn".into(),
                worker_id: Some("native-worker".into()),
            },
            sender_id: "a".repeat(32),
            event_id: "native-pending-event".into(),
            sequence: 1,
            kind: NativeAttentionKind::ApprovalRequested,
            request_id: Some("native-pending-request".into()),
            source_time_unix_ns: None,
        };
        store
            .admit_native_attention(&ExtensionId::parse("otlp.capture").unwrap(), &capture, None)
            .unwrap();

        let regular_page = store.query_sessions(&SessionQuery::latest(200)).unwrap();
        assert!(
            regular_page
                .sessions
                .iter()
                .all(|row| row.harness_id != source || row.session_id != "old-native-session")
        );
        let expected_cursor = regular_page.next_before.unwrap();
        let mut basic_published = false;
        let final_response = load_progressive_roster(
            &store,
            &db,
            query_roster_page(&store, None).unwrap(),
            || None,
            || None,
            &AtomicBool::new(false),
            &mut |response| {
                let WorkspaceResponse::Sessions(basic) = response else {
                    panic!("expected a basic roster");
                };
                assert_eq!(basic.sessions.len(), 200);
                assert!(
                    basic
                        .sessions
                        .iter()
                        .all(|row| !row.pending_status_known && !row.review_status_known)
                );
                basic_published = true;
                true
            },
        )
        .unwrap();
        assert!(basic_published);
        let WorkspaceResponse::Sessions(catalog) = final_response else {
            panic!("expected an enriched roster");
        };
        assert_eq!(catalog.sessions.len(), 201);
        let pinned = catalog
            .sessions
            .iter()
            .find(|row| row.harness_id == source.as_str() && row.session_id == "old-native-session")
            .expect("native pending owner is pinned");
        assert_eq!(pinned.pending_requests.len(), 1);
        assert!(pinned.pending_status_known);
        assert_eq!(pinned.snapshot_id, regular_page.snapshot_id);
        assert_eq!(pinned.state, None);
        assert_eq!(pinned.worker_id, None);
        let home = agenturm_ui::HomeSections::from_catalog(Some(&catalog));
        let [agenturm_ui::HomeRow::Request { session, request }] = home.needs_you.as_slice() else {
            panic!("the pinned request should appear on Home");
        };
        assert_eq!(
            catalog.sessions[*session].pending_requests[*request],
            pinned.pending_requests[0]
        );
        let other = catalog
            .sessions
            .iter()
            .find(|row| {
                row.harness_id == other_source.as_str() && row.session_id == pinned.session_id
            })
            .unwrap();
        assert_eq!(other.state.as_deref(), Some("running"));
        assert!(other.pending_status_known && other.pending_requests.is_empty());
        assert!(
            catalog.older.is_some(),
            "the regular page cursor remains available"
        );
        let cursor = catalog.older.as_ref().unwrap();
        assert_eq!(cursor.harness_id, expected_cursor.harness_id);
        assert_eq!(cursor.session_id, expected_cursor.session_id);
        assert_eq!(
            cursor.updated_at_unix_ns,
            expected_cursor.observed_at_unix_ns
        );
        assert_eq!(cursor.snapshot_id, expected_cursor.snapshot_id);
        let catalog_keys = catalog
            .sessions
            .iter()
            .map(|row| (row.harness_id.clone(), row.session_id.clone()))
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(catalog_keys.len(), catalog.sessions.len());
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn home_request_continuation_pins_exact_owners_at_the_original_snapshot() {
        use agenturm_kernel::ObservationIdentity;
        let dir = std::env::temp_dir().join(format!(
            "agenturm-request-continuation-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        let db = dir.join("history.sqlite");
        let mut store = Store::open_collector(&db).unwrap();
        let source = ExtensionId::parse("harness.codex").unwrap();
        let rows = (1..=201)
            .map(|i| {
                let mut identity =
                    ObservationIdentity::session(if i == 201 { "extra" } else { "first" });
                identity.turn_id = Some(format!("turn-{i}"));
                Observation {
                    harness_id: source.clone(),
                    event_id: format!("wait-{i}"),
                    revision: 0,
                    identity,
                    observed_at_unix_ns: i,
                    kind: ObservationKind::Lifecycle {
                        state: "paused".into(),
                        reason_code: Some("codex_approval_request".into()),
                    },
                }
            })
            .collect::<Vec<_>>();
        ObservationStore::commit(&mut store, source.as_str(), None, "requests", &rows).unwrap();
        let noise = ExtensionId::parse("harness.noise").unwrap();
        let newer = (0..200)
            .map(|i| Observation {
                harness_id: noise.clone(),
                event_id: format!("noise-{i}"),
                revision: 0,
                identity: ObservationIdentity::session(if i == 0 {
                    "extra".into()
                } else {
                    format!("noise-{i}")
                }),
                observed_at_unix_ns: 300 + i,
                kind: ObservationKind::SessionStarted,
            })
            .collect::<Vec<_>>();
        ObservationStore::commit(&mut store, noise.as_str(), None, "noise", &newer).unwrap();
        let ledger = agenturm_store::WorkspaceLedger::open(&db).unwrap();
        ledger
            .mark_request_seen(
                &agenturm_store::WorkspaceAnchor {
                    harness_id: source.clone(),
                    session_id: "first".into(),
                    turn_id: Some("turn-1".into()),
                    worker_id: None,
                },
                "wait-1",
                0,
            )
            .unwrap();
        let regular = query_roster_page(&store, None).unwrap();
        let catalog = load_session_catalog(&store, &db, None).unwrap();
        let (inventory, partial) =
            cockpit_workflows::pending_requests_with_seen(&store, &ledger).unwrap();
        let first = catalog
            .sessions
            .iter()
            .find(|row| row.harness_id == source.as_str() && row.session_id == "first")
            .unwrap();
        assert_eq!(inventory.len(), 201);
        assert!(
            first
                .pending_requests
                .iter()
                .all(|item| inventory.contains(item))
        );
        assert!(
            inventory
                .iter()
                .any(|item| item.event_id == "wait-1" && item.seen)
                && !partial
        );
        let from = catalog
            .request_continuation
            .clone()
            .expect("first request page has a continuation");
        assert_eq!(from.proof.snapshot_id, regular.snapshot_id);
        assert_eq!(
            catalog.older.as_ref().unwrap().session_id,
            regular.next_before.unwrap().session_id
        );
        assert_eq!(
            catalog
                .sessions
                .iter()
                .map(|row| row.pending_requests.len())
                .sum::<usize>(),
            200
        );
        assert!(
            catalog
                .notice
                .as_deref()
                .is_none_or(|notice| !notice.contains("Pending request coverage"))
        );
        assert!(
            !catalog
                .sessions
                .iter()
                .any(|row| row.harness_id == source.as_str() && row.session_id == "extra")
        );
        let mut replacement = rows.last().unwrap().clone();
        replacement.revision = 1;
        replacement.kind = ObservationKind::Lifecycle {
            state: "completed".into(),
            reason_code: None,
        };
        ObservationStore::commit(
            &mut store,
            source.as_str(),
            Some("requests"),
            "retired",
            &[replacement],
        )
        .unwrap();
        let mut invalid = from.clone();
        invalid.proof.history_identity = Some("different-history".into());
        assert!(more_requests(&store, &db, invalid, None).is_err());
        let WorkspaceResponse::MoreRequests {
            from: echoed,
            rows,
            next,
            partial,
        } = more_requests(&store, &db, from.clone(), None).unwrap()
        else {
            panic!("expected another request page")
        };
        assert_eq!(echoed, from);
        assert!(next.is_none() && !partial);
        let [row] = rows.as_slice() else {
            panic!("expected one exact owner")
        };
        assert_eq!(row.harness_id, source.as_str());
        assert_eq!(row.session_id, "extra");
        assert_eq!(row.snapshot_id, regular.snapshot_id);
        assert_eq!(row.pending_requests[0].event_id, "wait-201");
        assert!(inventory.contains(&row.pending_requests[0]));
        let (cli, partial) =
            cockpit_workflows::roster_pending(&store, &db, regular.snapshot_id).unwrap();
        assert_eq!(cli, inventory);
        assert!(!partial);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn workspace_traces_loads_trace_evidence_before_the_general_history_page_limit() {
        let mut store = Store::open(":memory:").unwrap();
        let trace_source = ExtensionId::parse("otlp.fixture").unwrap();
        let export = serde_json::json!({
            "resourceSpans": [{
                "scopeSpans": [{
                    "spans": [{
                        "traceId": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                        "spanId": "1111111111111111",
                        "startTimeUnixNano": "1",
                        "endTimeUnixNano": "2",
                        "attributes": [{
                            "key": "session.id",
                            "value": { "stringValue": "trace-session" }
                        }]
                    }]
                }]
            }]
        });
        let (traces, skipped, payloads) =
            trace_import::decode_json(export.to_string().as_bytes(), &trace_source, None, None)
                .unwrap();
        assert_eq!(skipped, 0);
        assert!(payloads.is_empty());
        trace_import::commit_with_store(&mut store, &trace_source, &traces).unwrap();

        let noisy_source = ExtensionId::parse("harness.fixture").unwrap();
        let noise = (0..INSPECT_PAGE_SIZE + 1)
            .map(|index| Observation {
                harness_id: noisy_source.clone(),
                event_id: format!("activity-{index:04}"),
                revision: 0,
                identity: agenturm_kernel::ObservationIdentity::session("busy-session"),
                observed_at_unix_ns: 10 + index as u64,
                kind: ObservationKind::Lifecycle {
                    state: "running".into(),
                    reason_code: None,
                },
            })
            .collect::<Vec<_>>();
        ObservationStore::commit(
            &mut store,
            noisy_source.as_str(),
            None,
            "noise-batch",
            &noise,
        )
        .unwrap();

        let mut app = AgenturmApp::empty_composition();
        let page = load_workspace_history(
            &mut app,
            &store,
            std::path::Path::new("unused.sqlite"),
            HistorySelection::All(WorkspaceView::Traces),
            None,
            false,
        )
        .unwrap();
        assert_eq!(page.snapshot.observations.len(), 1);
        assert!(matches!(
            &page.snapshot.observations[0].kind,
            ObservationKind::TraceSpan(span) if span.trace_id == "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        ));
        let pane = page.initial_pane.as_ref().unwrap();
        assert_eq!(page.evidence_tables[pane].rows.len(), 1);
        assert!(page.features.continuation.is_none());
    }

    #[test]
    fn workspace_findings_keeps_nonfailure_diagnostics_requests_and_evaluation_support() {
        use agenturm_kernel::native_review::{
            NativeRequest, NativeRequestKind, NativeRequestState,
        };
        use agenturm_kernel::retained_history::RetainedFindingMode;

        let mut store = Store::open(":memory:").unwrap();
        let trace_source = ExtensionId::parse("otlp.fixture").unwrap();
        let trace_id = "a".repeat(32);
        let span_id = "b".repeat(16);
        let trace = Observation {
            harness_id: trace_source.clone(),
            event_id: format!("otlp:{trace_id}:{span_id}"),
            revision: 0,
            identity: agenturm_kernel::ObservationIdentity::session("trace-session"),
            observed_at_unix_ns: 2,
            kind: ObservationKind::TraceSpan(agenturm_kernel::TraceSpan {
                trace_id: trace_id.clone(),
                span_id,
                parent_span_id: None,
                target_source_id: None,
                target_operation_id: None,
                started_at_unix_ns: 1,
                status: agenturm_kernel::TraceStatus::Ok,
            }),
        };
        ObservationStore::commit(&mut store, trace_source.as_str(), None, "trace", &[trace])
            .unwrap();
        store
            .import_eval_outcomes(
                &trace_source,
                &[agenturm_store::EvalOutcome {
                    trace_id,
                    passed: false,
                    task_id: None,
                    provider_model: None,
                    scores: Vec::new(),
                }],
            )
            .unwrap();

        let source = ExtensionId::parse("harness.fixture").unwrap();
        let seed = |event_id: &str, time, kind| {
            let mut identity = agenturm_kernel::ObservationIdentity::session("session");
            identity.turn_id = Some("turn".into());
            Observation {
                harness_id: source.clone(),
                event_id: event_id.into(),
                revision: 0,
                identity,
                observed_at_unix_ns: time,
                kind,
            }
        };
        let mut observations = vec![
            Observation {
                identity: agenturm_kernel::ObservationIdentity::source(),
                ..seed(
                    "diagnostic",
                    3,
                    ObservationKind::Diagnostic {
                        code: "possible_source_gap".into(),
                        severity: "warning".into(),
                    },
                )
            },
            seed(
                "approval",
                4,
                ObservationKind::NativeRequest(NativeRequest {
                    request_id: "c".repeat(64),
                    request_kind: NativeRequestKind::Approval,
                    state: NativeRequestState::Requested,
                }),
            ),
            seed(
                "failure",
                5,
                ObservationKind::Check {
                    category: "test".into(),
                    result: "failed".into(),
                },
            ),
        ];
        observations.extend((0..INSPECT_PAGE_SIZE + 10).map(|i| {
            seed(
                &format!("routine-{i:03}"),
                10 + i as u64,
                ObservationKind::Message {
                    role: "assistant".into(),
                },
            )
        }));
        ObservationStore::commit(&mut store, source.as_str(), None, "native", &observations)
            .unwrap();
        let page = load_workspace_history(
            &mut AgenturmApp::empty_composition(),
            &store,
            std::path::Path::new("unused.sqlite"),
            HistorySelection::All(WorkspaceView::Findings),
            None,
            false,
        )
        .unwrap();
        assert!(page.features.continuation.is_none());
        let (_, findings) = page.features.findings.unwrap();
        assert_eq!(findings.retained_mode, RetainedFindingMode::Projected);
        assert_eq!(findings.scanned, 4);
        assert!(!findings.evaluation_partial);
        assert_eq!(
            findings
                .groups
                .iter()
                .map(|group| group.kind)
                .collect::<BTreeSet<_>>(),
            BTreeSet::from(["Check", "Diagnostic", "Evaluation", "Request"]),
        );
    }

    #[test]
    fn session_work_log_surfaces_work_despite_newer_telemetry_crowding() {
        // Regression guard: a session page whose newest rows are all
        // usage telemetry must still surface the older work entries.
        // The unfiltered latest page contains only usage rows; the
        // WorkLog projection is applied before the page limit.
        let mut store = Store::open(":memory:").unwrap();
        let source = ExtensionId::parse("harness.fixture").unwrap();
        let row = |event_id: &str, ts: u64, kind: ObservationKind, operation: Option<&str>| {
            let mut identity = agenturm_kernel::ObservationIdentity::session("busy-session");
            identity.turn_id = Some("turn-1".into());
            identity.operation_id = operation.map(str::to_owned);
            Observation {
                harness_id: source.clone(),
                event_id: event_id.into(),
                revision: 0,
                identity,
                observed_at_unix_ns: ts,
                kind,
            }
        };
        let mut rows = vec![
            row(
                "user-1",
                10,
                ObservationKind::Message {
                    role: "user".into(),
                },
                None,
            ),
            row(
                "shell-start",
                11,
                ObservationKind::Tool {
                    category: "shell".into(),
                    result: "started".into(),
                    operation: None,
                },
                Some("call-1"),
            ),
            row(
                "shell-done",
                12,
                ObservationKind::Tool {
                    category: "shell".into(),
                    result: "succeeded".into(),
                    operation: None,
                },
                Some("call-1"),
            ),
            row(
                "life-end",
                13,
                ObservationKind::Lifecycle {
                    state: "completed".into(),
                    reason_code: None,
                },
                None,
            ),
        ];
        for index in 0..(INSPECT_PAGE_SIZE + 50) {
            rows.push(row(
                &format!("usage-{index:04}"),
                100 + index as u64,
                ObservationKind::Usage {
                    input_tokens: Some(1),
                    output_tokens: None,
                    cache_read_tokens: None,
                    cache_write_tokens: None,
                    total_tokens: Some(1),
                },
                None,
            ));
        }
        ObservationStore::commit(&mut store, source.as_str(), None, "crowded-batch", &rows)
            .unwrap();
        let snapshot_id = store
            .query_observations(&ObservationQuery::latest(1))
            .unwrap()
            .snapshot_id;
        let session = RecordedSession {
            harness_id: "harness.fixture".into(),
            provider_display_name: None,
            session_id: "busy-session".into(),
            worker_id: None,
            task_title: None,
            native_context: None,
            project_path: None,
            project_origin: None,
            updated_at_unix_ns: 1_000,
            snapshot_id,
            state: None,
            reason: None,
            turn_id: None,
            worker_failures: Vec::new(),
            worker_failures_truncated: false,
            parent_session_id: None,
            relationship_kind: None,
            review_version: agenturm_ui::ReviewVersion {
                receipt_sequence: 0,
                retained_observations: 0,
            },
            reviewed: false,
            review_status_known: true,
            pending_status_known: true,
            history_identity: None,
            pending_requests: Vec::new(),
            home_evidence: Default::default(),
        };

        let mut app = AgenturmApp::empty_composition();
        let start = std::time::Instant::now();
        let page = load_workspace_history(
            &mut app,
            &store,
            std::path::Path::new("unused.sqlite"),
            HistorySelection::Session(session, SessionView::Activity),
            None,
            false,
        )
        .unwrap();
        assert!(
            start.elapsed() < std::time::Duration::from_secs(10),
            "crowded session work-log load took {:?}",
            start.elapsed()
        );
        let pane = page.initial_pane.as_ref().unwrap();
        let table = &page.evidence_tables[pane];
        assert!(table.is_work_log());
        let labels = table
            .work_log
            .iter()
            .map(|entry| entry.label.as_str())
            .collect::<Vec<_>>();
        assert_eq!(labels, ["User request", "Shell command"]);
        assert!(page.features.continuation.is_none());

        // All-source Activity applies the same projection before the page
        // limit, so newer telemetry cannot crowd work out of the shared view.
        let workspace_page = load_workspace_history(
            &mut app,
            &store,
            std::path::Path::new("unused.sqlite"),
            HistorySelection::All(WorkspaceView::Activity),
            None,
            false,
        )
        .unwrap();
        let pane = workspace_page.initial_pane.as_ref().unwrap();
        let table = &workspace_page.evidence_tables[pane];
        assert!(table.is_work_log());
        let labels = table
            .work_log
            .iter()
            .map(|entry| entry.label.as_str())
            .collect::<Vec<_>>();
        assert_eq!(labels, ["User request", "Shell command"]);
        assert!(workspace_page.features.continuation.is_none());
    }

    #[test]
    fn cockpit_collector_queues_adapter_start_and_keeps_startup_failure_retryable() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "agenturm-deferred-collector-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let database = root.join("history.sqlite");
        let source = ConfiguredSource {
            plugin_id: "example.rust-pi-harness".into(),
            adapter: root.join("adapter"),
            source_root: root.join("sessions"),
            source_id: "harness.pi".into(),
            artifact_sha256: None,
            features: None,
            observation_format: ObservationFormat::default(),
        };
        let config = ValidatedCollectionConfig {
            provider_display_names: BTreeMap::new(),
            roster_formats: BTreeMap::new(),
            plugin_host: root.join("plugin-host"),
            sources: vec![source],
            host_capture: None,
            native_scope: None,
            follow: None,
        };
        let stop = Arc::new(AtomicBool::new(false));
        let store = Store::open_collector(&database).unwrap();
        let mut collector =
            ConfiguredCollector::with_local_store_deferred(config, database, store, Some(&stop))
                .unwrap();

        assert_eq!(collector.source_ids.len(), 1);
        assert_eq!(collector.pending_sources.len(), 1);
        assert!(collector.startup_failures.is_empty());
        let mut pending = collector.take_pending_source_starts();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].0.as_str(), "harness.pi");
        assert!(collector.source_start_in_flight());
        assert!(collector.take_pending_source_starts().is_empty());

        let (source, config) = pending.pop().unwrap();
        collector.complete_pending_source_start(source.clone(), config, Err("delayed".into()));
        assert!(!collector.source_start_in_flight());
        assert_eq!(collector.startup_failures.get(&source).unwrap(), "delayed");
        assert!(collector.take_pending_source_starts().is_empty());

        drop(collector);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn history_page_renders_worker_launch_without_resolution_wording() {
        let row = Observation {
            harness_id: ExtensionId::parse("harness.claude").unwrap(),
            event_id: "launch".into(),
            revision: 0,
            identity: agenturm_kernel::ObservationIdentity {
                scope: agenturm_kernel::ObservationScope::Session,
                session_id: Some("session-1".into()),
                worker_id: Some("parent".into()),
                turn_id: Some("turn-1".into()),
                operation_id: Some("operation-1".into()),
            },
            observed_at_unix_ns: 1,
            kind: ObservationKind::WorkerLaunch(agenturm_kernel::WorkerLaunch {
                child_worker_id: "child".into(),
            }),
        };
        let page = agenturm_kernel::ObservationPage {
            observations: vec![row],
            has_more: false,
            snapshot_id: agenturm_kernel::ReadSnapshot::new(0, None),
        };
        let data = history_page_data(page);
        let observation = &data["observations"][0]["observation"];
        assert_eq!(
            observation,
            &serde_json::json!({"kind":"worker_launch", "child_worker_id":"child"})
        );
        assert!(!observation.to_string().contains("completed"));
    }

    #[test]
    fn overview_preserves_recorded_lifecycle_turns_and_reasons() {
        let lifecycle =
            |event_id: &str, time, turn_id: Option<&str>, state: &str, reason: Option<&str>| {
                Observation {
                    harness_id: ExtensionId::parse("harness.codex").unwrap(),
                    event_id: event_id.into(),
                    revision: 0,
                    identity: agenturm_kernel::ObservationIdentity {
                        scope: agenturm_kernel::ObservationScope::Session,
                        session_id: Some("session-1".into()),
                        worker_id: None,
                        turn_id: turn_id.map(str::to_owned),
                        operation_id: None,
                    },
                    observed_at_unix_ns: time,
                    kind: ObservationKind::Lifecycle {
                        state: state.into(),
                        reason_code: reason.map(str::to_owned),
                    },
                }
            };
        let interrupted = lifecycle(
            "event-1",
            1,
            Some("turn-1"),
            "interrupted",
            Some("codex_task_aborted"),
        );
        let running = lifecycle("event-2", 2, None, "running", None);
        let completed = lifecycle("event-3", 3, Some("turn-2"), "completed", None);
        let values = |events: &[Observation]| {
            overview_rows(events)
                .into_iter()
                .map(|row| (row.label, row.value))
                .collect::<BTreeMap<_, _>>()
        };

        let ending = values(std::slice::from_ref(&interrupted));
        assert_eq!(
            ending["Latest lifecycle evidence"],
            "reason=codex_task_aborted · state=interrupted · harness.codex/session-1"
        );
        assert_eq!(ending["Lifecycle turn"], "turn-1");

        let ongoing = values(&[running.clone(), interrupted.clone()]);
        assert_eq!(ongoing["Lifecycle turn"], "not recorded");
        assert_eq!(ongoing["Ended turn"], "turn-1");
        assert_eq!(
            ongoing["Latest recorded turn end"],
            "reason=codex_task_aborted · state=interrupted · harness.codex/session-1"
        );

        let finished = values(&[running, completed, interrupted]);
        assert_eq!(finished["Lifecycle turn"], "turn-2");
        assert_eq!(
            finished["Latest lifecycle evidence"],
            "reason=not-recorded · state=completed · harness.codex/session-1"
        );
        assert!(!finished.contains_key("Latest recorded turn end"));
    }

    #[test]
    fn overview_exposes_latest_diagnostic_code_severity_and_scope() {
        let diagnostic = |event_id: &str,
                          timestamp,
                          scope,
                          session_id: Option<&str>,
                          code: &str,
                          severity: &str| Observation {
            harness_id: ExtensionId::parse("harness.pi").unwrap(),
            event_id: event_id.into(),
            revision: 0,
            identity: agenturm_kernel::ObservationIdentity {
                scope,
                session_id: session_id.map(str::to_owned),
                worker_id: None,
                turn_id: None,
                operation_id: None,
            },
            observed_at_unix_ns: timestamp,
            kind: ObservationKind::Diagnostic {
                code: code.into(),
                severity: severity.into(),
            },
        };
        let source = diagnostic(
            "source-gap",
            2,
            agenturm_kernel::ObservationScope::Source,
            None,
            "possible_source_gap",
            "warning",
        );
        let session = diagnostic(
            "session-gap",
            1,
            agenturm_kernel::ObservationScope::Session,
            Some("session-7"),
            "cursor_expired",
            "error",
        );

        let source_rows = overview_rows(std::slice::from_ref(&source));
        assert_eq!(
            source_rows
                .iter()
                .find(|row| row.label == "Latest diagnostic")
                .unwrap()
                .value,
            "possible_source_gap · warning · harness.pi · source"
        );
        let mixed_rows = overview_rows(&[source.clone(), session]);
        assert_eq!(
            mixed_rows
                .iter()
                .find(|row| row.label == "Latest diagnostic")
                .unwrap()
                .value,
            "possible_source_gap · warning · harness.pi · source",
            "newest evidence is selected by event time"
        );
        let corrected = Observation {
            revision: 2,
            kind: ObservationKind::Diagnostic {
                code: "cursor_expired".into(),
                severity: "error".into(),
            },
            ..source.clone()
        };
        let revised_rows = overview_rows(&[source.clone(), corrected]);
        assert_eq!(
            revised_rows
                .iter()
                .find(|row| row.label == "Latest diagnostic")
                .unwrap()
                .value,
            "cursor_expired · error · harness.pi · source",
            "equal-time revisions use the highest revision"
        );
        let latest_session = diagnostic(
            "session-latest",
            3,
            agenturm_kernel::ObservationScope::Session,
            Some("session-7"),
            "cursor_expired",
            "error",
        );
        let session_rows = overview_rows(&[latest_session]);
        assert_eq!(
            session_rows
                .iter()
                .find(|row| row.label == "Latest diagnostic")
                .unwrap()
                .value,
            "cursor_expired · error · harness.pi · session session-7"
        );
    }

    #[test]
    fn overview_counts_typed_message_roles_without_content() {
        let observation = Observation {
            harness_id: ExtensionId::parse("harness.codex").unwrap(),
            event_id: "message-1".into(),
            revision: 0,
            identity: agenturm_kernel::ObservationIdentity {
                scope: agenturm_kernel::ObservationScope::Session,
                session_id: Some("session-1".into()),
                worker_id: None,
                turn_id: Some("turn-1".into()),
                operation_id: None,
            },
            observed_at_unix_ns: 1,
            kind: ObservationKind::Message {
                role: "user".into(),
            },
        };
        let rows = overview_rows(&[observation]);
        let count = rows
            .iter()
            .find(|row| row.label == "Message role observations")
            .unwrap();
        assert_eq!(count.value, "1");
    }

    struct FixtureHarness;

    impl Harness for FixtureHarness {
        fn poll(&mut self) -> Result<Vec<agenturm_kernel::RawObservation>, String> {
            Ok(vec![agenturm_kernel::RawObservation {
                event_id: "fixture:event-1".into(),
                revision: 0,
                identity: agenturm_kernel::ObservationIdentity {
                    scope: agenturm_kernel::ObservationScope::Session,
                    session_id: Some("session-1".into()),
                    worker_id: None,
                    turn_id: None,
                    operation_id: None,
                },
                observed_at_unix_ns: 1,
                kind: agenturm_kernel::ObservationKind::Activity {
                    category: "tool".into(),
                },
            }])
        }
    }

    struct ActivityCount;

    impl Capability for ActivityCount {
        fn evaluate(
            &self,
            observations: &[agenturm_kernel::Observation],
        ) -> Result<Vec<agenturm_kernel::MetricRow>, String> {
            Ok(vec![agenturm_kernel::MetricRow {
                label: "Activity events".into(),
                value: observations.len().to_string(),
            }])
        }
    }

    struct ActivityPane;

    impl UiContribution for ActivityPane {
        fn build_pane(&self, snapshot: &Snapshot) -> Result<agenturm_kernel::PaneModel, String> {
            Ok(agenturm_kernel::PaneModel {
                title: "Activity".into(),
                rows: vec![agenturm_kernel::MetricRow {
                    label: "Events".into(),
                    value: snapshot.observations.len().to_string(),
                }],
            })
        }
    }

    #[test]
    fn empty_application_refresh_is_explicitly_empty() {
        let mut app = AgenturmApp::empty_composition();
        let snapshot = app.refresh();
        assert!(snapshot.observations.is_empty());
        assert!(snapshot.metrics.is_empty());
        assert!(snapshot.panes.is_empty());
        assert!(snapshot.failures.is_empty());
    }

    #[test]
    fn capture_diagnostics_cli_parses_bounded_saved_history_options() {
        assert_eq!(
            parse_command(&[
                "capture-diagnostics".into(),
                "--db".into(),
                "state.sqlite".into(),
            ])
            .unwrap(),
            Command::CaptureDiagnostics(capture_diagnostics::CaptureDiagnosticsOptions {
                db: PathBuf::from("state.sqlite"),
                json: false,
                limit: capture_diagnostics::DEFAULT_CAPTURE_DIAGNOSTICS_LIMIT,
            })
        );
        assert_eq!(
            parse_command(&[
                "capture-diagnostics".into(),
                "--db".into(),
                "state.sqlite".into(),
                "--json".into(),
                "--limit".into(),
                "64".into(),
            ])
            .unwrap(),
            Command::CaptureDiagnostics(capture_diagnostics::CaptureDiagnosticsOptions {
                db: PathBuf::from("state.sqlite"),
                json: true,
                limit: 64,
            })
        );
        assert!(parse_command(&["capture-diagnostics".into()]).is_err());
        assert!(
            parse_command(&[
                "capture-diagnostics".into(),
                "--db".into(),
                "state.sqlite".into(),
                "--limit".into(),
                "0".into(),
            ])
            .is_err()
        );
        assert!(
            parse_command(&[
                "capture-diagnostics".into(),
                "--db".into(),
                "state.sqlite".into(),
                "--limit".into(),
                "20000".into(),
            ])
            .is_err()
        );
    }

    #[test]
    fn command_parser_has_stable_help_version_and_status_commands() {
        assert_eq!(parse_command(&[]).unwrap(), Command::Help);
        assert_eq!(
            parse_command(&["--version".into()]).unwrap(),
            Command::Version
        );
        assert_eq!(parse_command(&["status".into()]).unwrap(), Command::Status);
        assert_eq!(
            parse_command(&[
                "service".into(),
                "install".into(),
                "--config".into(),
                "sources.json".into(),
                "--db".into(),
                "state.sqlite".into(),
            ])
            .unwrap(),
            Command::Service(ServiceCommand::Install {
                config: PathBuf::from("sources.json"),
                db: PathBuf::from("state.sqlite"),
                interval_ms: 2_000,
            })
        );
        assert_eq!(
            parse_command(&[
                "service".into(),
                "install".into(),
                "--config".into(),
                "sources.json".into(),
                "--db".into(),
                "state.sqlite".into(),
                "--interval-ms".into(),
                "500".into(),
            ])
            .unwrap(),
            Command::Service(ServiceCommand::Install {
                config: PathBuf::from("sources.json"),
                db: PathBuf::from("state.sqlite"),
                interval_ms: 500,
            })
        );
        assert!(
            parse_command(&[
                "service".into(),
                "install".into(),
                "--config".into(),
                "sources.json".into(),
                "--db".into(),
                "state.sqlite".into(),
                "--interval-ms".into(),
                "99".into(),
            ])
            .is_err()
        );
        assert_eq!(
            parse_command(&["inspect".into(), "--db".into(), "./state.sqlite".into()]).unwrap(),
            Command::Inspect(InspectOptions {
                db: PathBuf::from("./state.sqlite"),
                extensions: ResolvedExtensionCatalog::default(),
            })
        );
        assert_eq!(
            parse_command(&["query".into(), "--db".into(), "./state.sqlite".into()]).unwrap(),
            Command::Query(HistoryQueryOptions {
                db: PathBuf::from("./state.sqlite"),
                harness_id: None,
                session_id: None,
                before: None,
                snapshot_id: None,
                limit: 500,
            })
        );
        assert_eq!(
            parse_command(&[
                "query".into(),
                "--db".into(),
                "./state.sqlite".into(),
                "--snapshot-id".into(),
                "12".into(),
            ])
            .unwrap(),
            Command::Query(HistoryQueryOptions {
                db: PathBuf::from("./state.sqlite"),
                harness_id: None,
                session_id: None,
                before: None,
                snapshot_id: Some(12.into()),
                limit: 500,
            })
        );
        assert_eq!(
            parse_command(&[
                "query".into(),
                "--db".into(),
                "state.sqlite".into(),
                "--harness-id".into(),
                "harness.codex".into(),
                "--session-id".into(),
                "session-1".into(),
                "--limit".into(),
                "10".into(),
                "--before-timestamp-ns".into(),
                "42".into(),
                "--before-harness-id".into(),
                "harness.codex".into(),
                "--before-event-id".into(),
                "event-1".into(),
                "--before-revision".into(),
                "0".into(),
                "--snapshot-id".into(),
                "1".into(),
            ])
            .unwrap(),
            Command::Query(HistoryQueryOptions {
                db: PathBuf::from("state.sqlite"),
                harness_id: Some("harness.codex".into()),
                session_id: Some("session-1".into()),
                before: Some(ObservationPosition {
                    observed_at_unix_ns: 42,
                    harness_id: "harness.codex".into(),
                    event_id: "event-1".into(),
                    revision: 0,
                    snapshot_id: 1.into(),
                }),
                snapshot_id: Some(1.into()),
                limit: 10,
            })
        );
        assert!(
            parse_command(&[
                "query".into(),
                "--db".into(),
                "state.sqlite".into(),
                "--before-timestamp-ns".into(),
                "42".into(),
            ])
            .is_err()
        );
        assert!(
            parse_command(&[
                "query".into(),
                "--db".into(),
                "state.sqlite".into(),
                "--limit".into(),
                "16385".into(),
            ])
            .is_err()
        );
        assert!(
            parse_command(&[
                "query".into(),
                "--db".into(),
                "state.sqlite".into(),
                "--session-id".into(),
                "session 1".into(),
            ])
            .is_ok()
        );
        assert_eq!(
            parse_command(&[
                "collect".into(),
                "--config".into(),
                "sources.json".into(),
                "--db".into(),
                "state.sqlite".into(),
            ])
            .unwrap(),
            Command::Collect(ConfiguredCollectOptions {
                config: PathBuf::from("sources.json"),
                db: PathBuf::from("state.sqlite"),
                watch_interval: None,
            })
        );
        assert!(
            parse_command(&["collect".into(), "--config".into(), "sources.json".into()]).is_err()
        );
        assert_eq!(
            parse_command(&[
                "collect".into(),
                "--watch".into(),
                "--interval-ms".into(),
                "500".into(),
                "--db".into(),
                "state.sqlite".into(),
                "--config".into(),
                "sources.json".into(),
            ])
            .unwrap(),
            Command::Collect(ConfiguredCollectOptions {
                config: PathBuf::from("sources.json"),
                db: PathBuf::from("state.sqlite"),
                watch_interval: Some(Duration::from_millis(500)),
            })
        );
        assert!(
            parse_command(&[
                "collect".into(),
                "--config".into(),
                "sources.json".into(),
                "--db".into(),
                "state.sqlite".into(),
                "--interval-ms".into(),
                "500".into(),
            ])
            .is_err()
        );
        assert!(
            parse_command(&[
                "collect".into(),
                "--config".into(),
                "sources.json".into(),
                "--db".into(),
                "state.sqlite".into(),
                "--watch".into(),
                "--interval-ms".into(),
                "99".into(),
            ])
            .is_err()
        );
        assert!(parse_command(&["inspect".into()]).is_err());
        assert!(parse_command(&["inspect".into(), "--db".into(), String::new()]).is_err());
        assert!(parse_command(&["unknown".into()]).is_err());
    }

    #[cfg(unix)]
    fn extension_catalog_test_directory() -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let sequence = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "agenturm-app-extension-catalog-{}-{nonce}-{sequence}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        directory
    }

    #[cfg(unix)]
    fn extension_catalog_entry(plugin_id: &str, executable: &str) -> serde_json::Value {
        serde_json::json!({
            "plugin_id": plugin_id,
            "executable": executable,
            "sha256": "0000000000000000000000000000000000000000000000000000000000000000",
            "protocol": 1,
            "features": ["capability/1", "ui-contribution/1"],
            "grants": ["usage", "message-role"]
        })
    }

    #[cfg(unix)]
    fn write_extension_catalog(path: &std::path::Path, value: &serde_json::Value) {
        std::fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn inspect_resolves_only_selected_extension_entries_before_store_open() {
        let directory = extension_catalog_test_directory();
        let executable = directory.join("extension-fixture");
        std::fs::write(&executable, b"#!/bin/sh\nexit 0\n").unwrap();
        let metadata = std::fs::metadata(&executable).unwrap();
        let mut permissions = metadata.permissions();
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(0o755);
        std::fs::set_permissions(&executable, permissions).unwrap();

        let catalog_path = directory.join("extensions.json");
        let catalog = serde_json::json!({
            "version": 1,
            "extensions": [
                extension_catalog_entry("example.prompt-signals", "extension-fixture"),
                extension_catalog_entry("example.not-selected", "missing/unselected-plugin")
            ]
        });
        write_extension_catalog(&catalog_path, &catalog);

        let options = parse_command(&[
            "inspect".into(),
            "--extension".into(),
            "example.prompt-signals".into(),
            "--extension-catalog".into(),
            catalog_path.to_string_lossy().into_owned(),
            "--db".into(),
            "not-created.sqlite".into(),
        ])
        .unwrap();
        let Command::Inspect(options) = options else {
            panic!("inspect options expected");
        };
        assert_eq!(options.db, PathBuf::from("not-created.sqlite"));
        assert_eq!(options.extensions.extensions.len(), 1);
        let extension = &options.extensions.extensions[0];
        assert_eq!(extension.plugin_id.as_str(), "example.prompt-signals");
        assert_eq!(
            extension.executable,
            std::fs::canonicalize(executable).unwrap()
        );
        assert_eq!(extension.sha256, "0".repeat(64));
        assert_eq!(extension.protocol, 1);
        assert_eq!(
            extension.features,
            BTreeSet::from(["capability/1".into(), "ui-contribution/1".into()])
        );
        assert_eq!(
            extension.grants,
            BTreeSet::from(["usage".into(), "message-role".into()])
        );

        let database = directory.join("must-not-open.sqlite");
        let error = execute_inspect_ui(&InspectOptions {
            db: database.clone(),
            extensions: options.extensions,
        })
        .unwrap_err();
        assert!(error.contains("SHA-256 mismatch"));
        assert!(!database.exists());

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn cockpit_enables_only_selected_user_extensions_and_accepts_explicit_inspect_flags() {
        let directory = extension_catalog_test_directory();
        let config_home = directory.join("xdg");
        let home = directory.join("home");
        let config_dir = config_home.join("agenturm-rust");
        std::fs::create_dir_all(&config_dir).unwrap();
        let catalog_path = config_dir.join("extensions.json");
        let defaults =
            || default_cockpit_extensions(Some(config_home.as_os_str()), Some(home.as_os_str()));
        assert!(defaults().unwrap().extensions.is_empty());
        write_extension_catalog(
            &catalog_path,
            &serde_json::json!({
                "version": 1, "enabled": [], "extensions": []
            }),
        );
        assert!(defaults().unwrap().extensions.is_empty());

        let plugin = directory.join("plugin");
        std::fs::write(&plugin, b"#!/bin/sh\nexit 0\n").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&plugin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut catalog = serde_json::json!({
            "version": 1,
            "extensions": [
                extension_catalog_entry("example.selected", plugin.to_str().unwrap()),
                extension_catalog_entry("example.unselected", "missing")
            ]
        });
        write_extension_catalog(&catalog_path, &catalog);
        assert!(defaults().unwrap().extensions.is_empty());
        catalog["enabled"] = serde_json::json!(["example.selected"]);
        write_extension_catalog(&catalog_path, &catalog);
        let selected = defaults().unwrap();
        assert_eq!(selected.extensions.len(), 1);
        assert_eq!(
            selected.extensions[0].plugin_id.as_str(),
            "example.selected"
        );

        let fallback = home.join(".config/agenturm-rust");
        std::fs::create_dir_all(&fallback).unwrap();
        write_extension_catalog(&fallback.join("extensions.json"), &catalog);
        assert_eq!(
            default_cockpit_extensions(Some("relative".as_ref()), Some(home.as_os_str())).unwrap(),
            selected
        );

        let command = parse_command(&[
            "cockpit".into(),
            "--db".into(),
            "existing.sqlite".into(),
            "--extension-catalog".into(),
            catalog_path.to_string_lossy().into_owned(),
            "--extension".into(),
            "example.selected".into(),
        ])
        .unwrap();
        assert_eq!(
            command,
            Command::Cockpit {
                db: Some("existing.sqlite".into()),
                extensions: selected,
            }
        );
        assert!(
            execute_cockpit_with_extensions(
                Some(&config_dir.join("must-not-open.sqlite")),
                defaults().unwrap(),
            )
            .unwrap_err()
            .contains("SHA-256 mismatch")
        );
        assert!(!config_dir.join("must-not-open.sqlite").exists());

        catalog["enabled"] = serde_json::json!(["example.absent"]);
        write_extension_catalog(&catalog_path, &catalog);
        assert!(defaults().unwrap_err().contains("not present in catalog"));
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn inspect_requires_catalog_selection_and_rejects_duplicate_unknown_and_excess_ids() {
        let directory = extension_catalog_test_directory();
        let catalog_path = directory.join("extensions.json");
        let catalog = serde_json::json!({
            "version": 1,
            "extensions": [extension_catalog_entry("example.one", "missing-plugin")]
        });
        write_extension_catalog(&catalog_path, &catalog);
        let catalog_arg = catalog_path.to_string_lossy().into_owned();

        assert!(
            parse_command(&[
                "inspect".into(),
                "--db".into(),
                "state.sqlite".into(),
                "--extension".into(),
                "example.one".into(),
            ])
            .unwrap_err()
            .contains("requires --extension-catalog")
        );
        assert!(
            parse_command(&[
                "inspect".into(),
                "--db".into(),
                "state.sqlite".into(),
                "--extension-catalog".into(),
                catalog_arg.clone(),
            ])
            .unwrap_err()
            .contains("requires at least one --extension")
        );
        assert!(
            parse_command(&[
                "inspect".into(),
                "--db".into(),
                "state.sqlite".into(),
                "--extension-catalog".into(),
                catalog_arg.clone(),
                "--extension".into(),
                "example.one".into(),
                "--extension".into(),
                "example.one".into(),
            ])
            .unwrap_err()
            .contains("duplicate extension selection")
        );
        assert!(
            parse_command(&[
                "inspect".into(),
                "--db".into(),
                "state.sqlite".into(),
                "--extension-catalog".into(),
                catalog_arg.clone(),
                "--extension".into(),
                "example.unknown".into(),
            ])
            .unwrap_err()
            .contains("not present in catalog")
        );

        let mut too_many = vec![
            "inspect".into(),
            "--db".into(),
            "state.sqlite".into(),
            "--extension-catalog".into(),
            catalog_arg,
        ];
        for _ in 0..=MAX_ENABLED_PROCESS_EXTENSIONS {
            too_many.extend(["--extension".into(), "example.one".into()]);
        }
        assert!(
            parse_command(&too_many)
                .unwrap_err()
                .contains("at most 4 extensions")
        );

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn extension_catalog_rejects_bad_schema_declarations_and_oversized_files() {
        let directory = extension_catalog_test_directory();
        let executable = directory.join("plugin");
        std::fs::write(&executable, b"#!/bin/sh\nexit 0\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        let catalog_path = directory.join("extensions.json");
        let valid_entry = extension_catalog_entry("example.selected", "plugin");
        let selected = vec!["example.selected".to_owned()];

        let invalid_catalogs = [
            serde_json::json!({"version":2,"extensions":[valid_entry.clone()]}),
            serde_json::json!({"version":1,"extensions":[valid_entry.clone(),valid_entry.clone()]}),
            serde_json::json!({"version":1,"extensions":[{
                "plugin_id":"example.selected","executable":"plugin","sha256":"ABCDEF",
                "protocol":1,"features":["capability/1"],"grants":[]
            }]}),
            serde_json::json!({"version":1,"extensions":[{
                "plugin_id":"example.selected","executable":"plugin","sha256":"0000000000000000000000000000000000000000000000000000000000000000",
                "protocol":2,"features":["capability/1"],"grants":[]
            }]}),
            serde_json::json!({"version":1,"extensions":[{
                "plugin_id":"example.selected","executable":"plugin","sha256":"0000000000000000000000000000000000000000000000000000000000000000",
                "protocol":1,"features":["capability/1","unknown/1"],"grants":[]
            }]}),
            serde_json::json!({"version":1,"extensions":[{
                "plugin_id":"example.selected","executable":"plugin","sha256":"0000000000000000000000000000000000000000000000000000000000000000",
                "protocol":1,"features":["capability/1"],"grants":["raw-content"]
            }]}),
            serde_json::json!({"version":1,"extensions":[{
                "plugin_id":"example.selected","executable":"plugin","sha256":"0000000000000000000000000000000000000000000000000000000000000000",
                "protocol":1,"features":["capability/1","capability/1"],"grants":[]
            }]}),
            serde_json::json!({"version":1,"extensions":[{
                "plugin_id":"example.selected","executable":"plugin","sha256":"0000000000000000000000000000000000000000000000000000000000000000",
                "protocol":1,"features":["capability/1"],"grants":["usage","usage"]
            }]}),
        ];
        for catalog in invalid_catalogs {
            write_extension_catalog(&catalog_path, &catalog);
            assert!(load_process_extension_catalog(&catalog_path, &selected).is_err());
        }

        write_extension_catalog(
            &catalog_path,
            &serde_json::json!({
                "version": 1,
                "extensions": [valid_entry],
                "unexpected": true
            }),
        );
        assert!(load_process_extension_catalog(&catalog_path, &selected).is_err());

        std::fs::write(
            &catalog_path,
            vec![b' '; MAX_PLUGIN_CATALOG_BYTES as usize + 1],
        )
        .unwrap();
        assert!(
            load_process_extension_catalog(&catalog_path, &selected)
                .unwrap_err()
                .contains("64 KiB limit")
        );

        let over_count = serde_json::json!({
            "version": 1,
            "extensions": (0..=MAX_PROCESS_EXTENSION_CATALOG_ENTRIES)
                .map(|index| extension_catalog_entry(&format!("example.plugin-{index}"), "plugin"))
                .collect::<Vec<_>>()
        });
        write_extension_catalog(&catalog_path, &over_count);
        assert!(load_process_extension_catalog(&catalog_path, &selected).is_err());

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn ingest_requires_every_explicit_source_and_storage_path() {
        let args = [
            "ingest-codex-usage",
            "--plugin-host",
            "/bin/agenturm-plugin-host",
            "--adapter",
            "/bin/agenturm-codex-harness",
            "--source-root",
            "/tmp/codex.jsonl",
            "--db",
            "/tmp/agenturm.sqlite",
            "--source-id",
            "harness.codex",
        ]
        .map(str::to_owned);
        let Command::Ingest(codex) = parse_command(&args).unwrap() else {
            panic!("Codex usage command must parse as ingestion");
        };
        assert_eq!(codex.plugin_id, CODEX_PLUGIN_ID);
        assert!(parse_command(&args[..args.len() - 2]).is_err());
        let mut duplicate = args.to_vec();
        duplicate.extend(["--db".into(), "/tmp/other.sqlite".into()]);
        assert!(parse_command(&duplicate).is_err());

        let generic = [
            "ingest-usage",
            "--plugin-id",
            "example.rust-pi-harness",
            "--plugin-host",
            "/bin/agenturm-plugin-host",
            "--adapter",
            "/bin/agenturm-pi-harness",
            "--source-root",
            "/tmp/pi.jsonl",
            "--db",
            "/tmp/agenturm.sqlite",
            "--source-id",
            "harness.pi",
        ]
        .map(str::to_owned);
        let Command::Ingest(pi) = parse_command(&generic).unwrap() else {
            panic!("generic usage command must parse as ingestion");
        };
        assert_eq!(pi.plugin_id, "example.rust-pi-harness");
        assert!(parse_command(&generic[..2]).is_err());
    }

    #[test]
    fn history_query_reopens_store_and_returns_a_reusable_older_cursor() {
        use agenturm_store::{
            ObservationBatch, ObservationIdentity as StoredIdentity, ObservationKind as StoredKind,
            StoredObservation,
        };
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "agenturm-query-app-{}-{id}.sqlite",
            std::process::id()
        ));
        let mut store = Store::open(&path).unwrap();
        let make_event = |event_id: &str, timestamp| StoredObservation {
            event_id: event_id.into(),
            revision: 0,
            identity: StoredIdentity {
                scope: agenturm_store::StoredScope::Session,
                session_id: Some("session-a".into()),
                worker_id: None,
                turn_id: None,
                operation_id: None,
            },
            observed_at_unix_ns: timestamp,
            kind: StoredKind::Usage {
                input_tokens: Some(10),
                output_tokens: Some(5),
                cache_read_tokens: None,
                cache_write_tokens: None,
                total_tokens: Some(15),
            },
        };
        let mut check_event = make_event("event-1", 10);
        check_event.kind = StoredKind::Check {
            category: "lint".into(),
            result: "passed".into(),
        };
        let mut lifecycle_event = make_event("event-2", 20);
        lifecycle_event.kind = StoredKind::Lifecycle {
            state: "interrupted".into(),
            reason_code: Some("codex_task_aborted".into()),
        };
        let mut tool_event = make_event("event-3", 30);
        tool_event.kind = StoredKind::Tool {
            category: "shell".into(),
            result: "failed".into(),
            operation: None,
        };
        let mut message_event = make_event("event-4", 15);
        message_event.kind = StoredKind::Message {
            role: "assistant".into(),
        };
        let mut source_diagnostic = make_event("event-5", 25);
        source_diagnostic.identity = StoredIdentity {
            scope: agenturm_store::StoredScope::Source,
            session_id: None,
            worker_id: None,
            turn_id: None,
            operation_id: None,
        };
        source_diagnostic.kind = StoredKind::Diagnostic {
            code: "possible_source_gap".into(),
            severity: "warning".into(),
        };
        store
            .commit_batch(&ObservationBatch {
                request_id: "query-app-request".into(),
                source_id: "harness.codex".into(),
                expected_cursor: None,
                next_cursor: "cursor-1".into(),
                observations: vec![
                    check_event,
                    lifecycle_event,
                    tool_event,
                    message_event,
                    source_diagnostic,
                ],
            })
            .unwrap();
        drop(store);

        let first = execute_query(&HistoryQueryOptions {
            db: path.clone(),
            harness_id: Some("harness.codex".into()),
            session_id: Some("session-a".into()),
            before: None,
            snapshot_id: None,
            limit: 2,
        })
        .unwrap();
        let first: serde_json::Value = serde_json::from_str(&first).unwrap();
        assert_eq!(first["has_more"], true);
        assert_eq!(first["observations"][0]["event_id"], "event-2");
        assert_eq!(first["observations"][1]["event_id"], "event-3");
        assert_eq!(first["observations"][1]["observation"]["kind"], "tool");
        assert_eq!(first["observations"][1]["observation"]["category"], "shell");
        assert_eq!(first["observations"][1]["observation"]["result"], "failed");
        assert_eq!(first["observations"][0]["observation"]["kind"], "lifecycle");
        assert_eq!(
            first["observations"][0]["observation"]["state"],
            "interrupted"
        );
        assert_eq!(
            first["observations"][0]["observation"]["reason_code"],
            "codex_task_aborted"
        );
        let cursor = &first["next_before"];
        let older = execute_query(&HistoryQueryOptions {
            db: path.clone(),
            harness_id: Some("harness.codex".into()),
            session_id: Some("session-a".into()),
            before: Some(ObservationPosition {
                observed_at_unix_ns: cursor["observed_at_unix_ns"]
                    .as_str()
                    .unwrap()
                    .parse()
                    .unwrap(),
                harness_id: cursor["harness_id"].as_str().unwrap().into(),
                event_id: cursor["event_id"].as_str().unwrap().into(),
                revision: cursor["revision"].as_u64().unwrap() as u32,
                snapshot_id: cursor["snapshot_id"].as_str().unwrap().parse().unwrap(),
            }),
            snapshot_id: Some(cursor["snapshot_id"].as_str().unwrap().parse().unwrap()),
            limit: 2,
        })
        .unwrap();
        let older: serde_json::Value = serde_json::from_str(&older).unwrap();
        assert_eq!(older["has_more"], false);
        assert!(older["next_before"].is_null());
        assert_eq!(older["observations"][0]["event_id"], "event-1");
        assert_eq!(older["observations"][0]["observation"]["kind"], "check");
        assert_eq!(older["observations"][0]["observation"]["category"], "lint");
        assert_eq!(older["observations"][0]["observation"]["result"], "passed");
        assert_eq!(older["observations"][1]["observation"]["kind"], "message");
        assert_eq!(older["observations"][1]["observation"]["role"], "assistant");
        let all_scopes = execute_query(&HistoryQueryOptions {
            db: path.clone(),
            harness_id: Some("harness.codex".into()),
            session_id: None,
            before: None,
            snapshot_id: None,
            limit: 10,
        })
        .unwrap();
        let all_scopes: serde_json::Value = serde_json::from_str(&all_scopes).unwrap();
        let source_row = all_scopes["observations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["event_id"] == "event-5")
            .unwrap();
        assert_eq!(source_row["identity"]["scope"], "source");
        assert!(source_row["identity"]["session_id"].is_null());
        assert_eq!(source_row["observation"]["code"], "possible_source_gap");
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn retained_content_source_resolves_only_configured_members_with_pinned_adapters() {
        let root = std::env::temp_dir().join(format!(
            "agenturm-retained-content-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let sessions = root.join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let transcript = sessions.join("retained.jsonl");
        std::fs::write(
            &transcript,
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"retained\"}}\n",
        )
        .unwrap();
        let selection: discovery::FollowDiscovery = serde_json::from_value(serde_json::json!({
            "codex_root": sessions, "pi_root": root.join("missing-pi"), "sessions_per_harness": 1
        }))
        .unwrap();
        let source = selection.sources().unwrap().into_iter().next().unwrap();
        let id = ExtensionId::parse(&source.source_id).unwrap();
        let plugin_id = source.plugin_id.clone();
        let mut config = ValidatedCollectionConfig {
            provider_display_names: BTreeMap::new(),
            roster_formats: BTreeMap::new(),
            plugin_host: root.join("plugin-host"),
            sources: Vec::new(),
            host_capture: None,
            native_scope: None,
            follow: Some(FollowSources {
                selection,
                catalog: BTreeMap::from([(
                    plugin_id.clone(),
                    ValidatedAdapter {
                        display_name: None,
                        roster_format: None,
                        adapter: root.join("adapter"),
                        sha256: "a".repeat(64),
                        features: vec!["source-adapter/1".into()],
                        observation_format: ObservationFormat::default(),
                        discovery: None,
                    },
                )]),
                base: root.clone(),
                schedule: discovery::FollowSchedule::default(),
                capacity: 1,
                coverage: discovery::DiscoveryCoverage::default(),
            }),
        };
        let resolved = config.content_source(&id).unwrap();
        assert_eq!(resolved.source_root, transcript);
        assert_eq!(resolved.plugin_id, plugin_id);
        assert_eq!(
            resolved.artifact_sha256.as_deref(),
            Some("a".repeat(64).as_str())
        );
        assert!(
            config
                .content_source(&ExtensionId::parse("harness.codex.unconfigured").unwrap())
                .is_err()
        );
        config.follow.as_mut().unwrap().catalog.clear();
        assert!(
            config
                .content_source(&id)
                .unwrap_err()
                .contains("pinned adapter")
        );
        std::fs::remove_dir_all(root).unwrap();
        assert!(config.content_source(&id).is_err());
    }

    #[test]
    fn history_query_does_not_create_a_missing_database() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "agenturm-query-missing-{}-{nonce}.sqlite",
            std::process::id()
        ));
        assert!(!path.exists());
        let result = execute_query(&HistoryQueryOptions {
            db: path.clone(),
            harness_id: None,
            session_id: None,
            before: None,
            snapshot_id: None,
            limit: 1,
        });
        assert!(result.is_err());
        assert!(!path.exists());

        std::fs::write(&path, []).unwrap();
        let result = execute_query(&HistoryQueryOptions {
            db: path.clone(),
            harness_id: None,
            session_id: None,
            before: None,
            snapshot_id: None,
            limit: 1,
        });
        assert!(result.is_err());
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
        for suffix in ["-wal", "-shm"] {
            assert!(!std::path::PathBuf::from(format!("{}{suffix}", path.display())).exists());
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn status_output_does_not_claim_unwired_components() {
        let status = render(Command::Status);
        assert!(status.contains("Registered harnesses: 0"));
        assert!(status.contains("Production storage service: not connected"));
        assert!(status.contains("Registered-plugin observation decoder: available"));
        assert!(status.contains(
            "Configured multi-source collection: one-shot and foreground watch available"
        ));
        #[cfg(target_os = "linux")]
        let expected_service =
            "Managed user service: Linux systemd install/status/uninstall available";
        #[cfg(target_os = "macos")]
        let expected_service =
            "Managed user service: macOS launchd install/status/uninstall available";
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let expected_service = "Managed user service: management unavailable";
        assert!(status.contains(expected_service));
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn service_database_overlap_resolves_symlinks_before_missing_source_suffixes() {
        use std::os::unix::fs::symlink;

        let root = std::env::temp_dir().join(format!(
            "agenturm-service-path-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let database_directory = root.join("database");
        std::fs::create_dir_all(&database_directory).unwrap();
        let source_alias = root.join("source-alias");
        symlink(&database_directory, &source_alias).unwrap();
        let source = ConfiguredSource {
            plugin_id: "example.rust-pi-harness".into(),
            adapter: PathBuf::from("/bin/true"),
            source_root: source_alias.join("new-source-root"),
            source_id: "harness.pi".into(),
            artifact_sha256: None,
            features: None,
            observation_format: ObservationFormat::default(),
        };
        assert!(
            validate_service_database_isolation(
                &database_directory.join("agenturm.sqlite"),
                std::slice::from_ref(&source)
            )
            .is_err()
        );
        let dangling_alias = root.join("dangling-source-alias");
        symlink(
            database_directory.join("future-source-root"),
            &dangling_alias,
        )
        .unwrap();
        let dangling_source = ConfiguredSource {
            source_root: dangling_alias,
            ..source
        };
        assert!(
            validate_service_database_isolation(
                &database_directory.join("agenturm.sqlite"),
                &[dangling_source]
            )
            .is_err()
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn global_store_failures_make_collection_report_fail() {
        let mut snapshot = Snapshot::default();
        snapshot.failures.push(agenturm_kernel::ExtensionFailure {
            extension_id: ExtensionId::parse("kernel.store").unwrap(),
            stage: agenturm_kernel::ExtensionStage::AdmissionRead,
            message: "injected durable history read failure".into(),
        });
        let report = build_collection_report(&[], &BTreeMap::new(), &snapshot, false);
        assert_eq!(report.failed_sources, 0);
        assert_eq!(report.global_failures.len(), 1);
        assert!(
            report
                .summary
                .contains("0 sources checked; 0 source failures; 1 global failure")
        );
        assert!(report.summary.contains("storage: AdmissionRead"));
        assert!(report.has_failures());
    }

    #[test]
    fn one_source_poll_failure_does_not_hide_another_admission() {
        let failed_source = ExtensionId::parse("harness.failed").unwrap();
        let healthy_source = ExtensionId::parse("harness.healthy").unwrap();
        let mut snapshot = Snapshot::default();
        snapshot.failures.push(agenturm_kernel::ExtensionFailure {
            extension_id: failed_source.clone(),
            stage: agenturm_kernel::ExtensionStage::AdmissionPoll,
            message: "injected source poll failure".into(),
        });
        snapshot.admissions.insert(
            healthy_source.clone(),
            agenturm_kernel::AdmissionStatus {
                inserted: 2,
                replay: false,
                skipped_unprojected_facts: 0,
                source_ack_sent: true,
            },
        );
        let report = build_collection_report(
            &[failed_source, healthy_source],
            &BTreeMap::new(),
            &snapshot,
            false,
        );
        assert!(report.summary.contains("harness.failed: AdmissionPoll"));
        assert!(
            report
                .summary
                .contains("harness.healthy: committed 2 observation")
        );
        assert!(report.summary.contains("ACK sent=true"));
        assert_eq!(report.failed_sources, 1);
        assert!(report.has_failures());
    }

    #[test]
    fn shutdown_cancellation_is_reported_without_becoming_a_source_failure() {
        let source_id = ExtensionId::parse("harness.cancelled").unwrap();
        let mut snapshot = Snapshot::default();
        snapshot.failures.push(agenturm_kernel::ExtensionFailure {
            extension_id: source_id.clone(),
            stage: agenturm_kernel::ExtensionStage::AdmissionPoll,
            message: "source operation cancelled".into(),
        });
        let report = build_collection_report(&[source_id], &BTreeMap::new(), &snapshot, true);
        assert!(report.summary.contains("poll cancelled by shutdown"));
        assert_eq!(report.failed_sources, 0);
        assert!(!report.has_failures());
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn host_only_collection_validates_explicit_v2_capture_and_interval() {
        let parse = |config: &str| {
            let config = serde_json::from_str(config).unwrap();
            validate_collection_config(config, std::env::current_dir().unwrap(), true)
        };
        let config =
            parse(r#"{"version":2,"host":{"source_id":"host.workstation","interval_ms":1000}}"#)
                .unwrap();
        assert!(config.sources.is_empty());
        assert_eq!(
            config.host_capture.unwrap().source.as_str(),
            "host.workstation"
        );
        for invalid in [
            r#"{"version":1,"host":{"source_id":"host.workstation"}}"#,
            r#"{"version":2,"host":{"source_id":"host.workstation","interval_ms":999}}"#,
            r#"{"version":2,"host":{"source_id":"host.workstation","interval_ms":60001}}"#,
            r#"{"version":2,"host":{"source_id":"harness.outside"}}"#,
            r#"{"version":2}"#,
        ] {
            assert!(parse(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn collection_config_resolves_relative_paths_and_rejects_duplicate_sources() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "agenturm-app-config-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let config_path = directory.join("sources.json");
        std::fs::write(
            &config_path,
            r#"{"version":1,"plugin_host":"bin/agenturm-plugin-host","sources":[{"plugin_id":"example.rust-pi-harness","adapter":"bin/agenturm-pi-harness","source_root":"data/pi.jsonl","source_id":"harness.pi"},{"plugin_id":"example.rust-codex-harness","adapter":"bin/agenturm-codex-harness","source_root":"data/codex.jsonl","source_id":"harness.codex"}]}"#,
        )
        .unwrap();
        let config = load_collection_config(&config_path).unwrap();
        assert_eq!(config.sources.len(), 2);
        assert_eq!(
            config.plugin_host,
            directory.join("bin/agenturm-plugin-host")
        );
        assert_eq!(
            config.sources[0].adapter,
            directory.join("bin/agenturm-pi-harness")
        );
        assert_eq!(config.sources[1].source_id, "harness.codex");

        let relative_path = PathBuf::from(format!(
            ".agenturm-config-relative-{}-{nonce}.json",
            std::process::id()
        ));
        std::fs::write(
            &relative_path,
            r#"{"version":1,"plugin_host":"host","sources":[{"plugin_id":"example.harness","adapter":"adapter","source_root":"root","source_id":"harness.relative"}]}"#,
        )
        .unwrap();
        let relative_config = load_collection_config(&relative_path).unwrap();
        assert!(relative_config.plugin_host.is_absolute());
        assert!(relative_config.sources[0].source_root.is_absolute());
        std::fs::remove_file(relative_path).unwrap();

        std::fs::write(
            &config_path,
            r#"{"version":1,"plugin_host":"host","sources":[{"plugin_id":"example.harness","adapter":"adapter","source_root":"root","source_id":"harness.same"},{"plugin_id":"example.harness","adapter":"adapter","source_root":"root","source_id":"harness.same"}]}"#,
        )
        .unwrap();
        assert!(
            load_collection_config(&config_path)
                .unwrap_err()
                .contains("duplicate source ID")
        );

        std::fs::write(
            &config_path,
            r#"{"version":1,"plugin_host":"host","sources":[{"plugin_id":"example.harness","adapter":"sub/../adapter","source_root":"root","source_id":"harness.one"},{"plugin_id":"example.harness","adapter":"adapter","source_root":"root","source_id":"harness.two"}]}"#,
        )
        .unwrap();
        assert!(
            load_collection_config(&config_path)
                .unwrap_err()
                .contains("cannot be configured twice")
        );

        std::fs::write(
            &config_path,
            r#"{"version":1,"plugin_host":"host","sources":[{"plugin_id":"example.harness","adapter":"","source_root":"root","source_id":"harness.one"}]}"#,
        )
        .unwrap();
        assert!(
            load_collection_config(&config_path)
                .unwrap_err()
                .contains("must not be empty")
        );

        std::fs::write(
            &config_path,
            r#"{"version":1,"plugin_host":"","sources":[{"plugin_id":"example.harness","adapter":"adapter","source_root":"root","source_id":"harness.one"}]}"#,
        )
        .unwrap();
        assert!(
            load_collection_config(&config_path)
                .unwrap_err()
                .contains("plugin host path must not be empty")
        );

        let sources = (0..MAX_CONFIGURED_SOURCES)
            .map(|index| {
                serde_json::json!({
                    "plugin_id": "example.harness",
                    "adapter": format!("adapter-{index}"),
                    "source_root": format!("root-{index}"),
                    "source_id": format!("harness.source-{index}")
                })
            })
            .collect::<Vec<_>>();
        let at_limit = serde_json::json!({
            "version": 1,
            "plugin_host": "host",
            "sources": sources
        });
        std::fs::write(&config_path, serde_json::to_vec(&at_limit).unwrap()).unwrap();
        assert_eq!(
            load_collection_config(&config_path).unwrap().sources.len(),
            16
        );

        let over_limit = serde_json::json!({
            "version": 1,
            "plugin_host": "host",
            "sources": (0..=MAX_CONFIGURED_SOURCES)
                .map(|index| serde_json::json!({
                    "plugin_id": "example.harness",
                    "adapter": format!("adapter-{index}"),
                    "source_root": format!("root-{index}"),
                    "source_id": format!("harness.source-{index}")
                }))
                .collect::<Vec<_>>()
        });
        std::fs::write(&config_path, serde_json::to_vec(&over_limit).unwrap()).unwrap();
        assert!(
            load_collection_config(&config_path)
                .unwrap_err()
                .contains("1 to 16 sources")
        );

        std::fs::write(
            &config_path,
            vec![b' '; MAX_COLLECTION_CONFIG_BYTES as usize + 1],
        )
        .unwrap();
        assert!(
            load_collection_config(&config_path)
                .unwrap_err()
                .contains("256 KiB limit")
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn discover_cli_accepts_follow_and_rejects_duplicate_flags() {
        let parse = |args: &[&str]| {
            parse_command(&args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>())
        };
        assert_eq!(
            parse(&["discover", "--sessions-per-harness", "1", "--follow"]).unwrap(),
            Command::Discover {
                sessions_per_harness: 1,
                follow: true
            }
        );
        assert!(parse(&["discover", "--follow", "--follow"]).is_err());
        assert!(parse(&["discover", "--follow", "--sessions-per-harness", "0"]).is_err());
    }

    #[test]
    fn version_two_collection_config_resolves_and_pins_catalog_plugins_before_store_open() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "agenturm-plugin-catalog-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let adapter = directory.join("adapter.bin");
        std::fs::write(&adapter, b"adapter-artifact").unwrap();
        let catalog_path = directory.join("plugins.json");
        let catalog = serde_json::json!({
            "version": 1,
            "plugins": [{
                "plugin_id": "example.rust-pi-harness",
                "adapter": "adapter.bin",
                "sha256": "2de1f3a1752dc35308e48cde8ee2e146620d022fa0974ffbd4acf078bcb665f0",
                "protocol": 1,
                "features": ["source-adapter/1", "configured-root/1"]
            }]
        });
        std::fs::write(&catalog_path, serde_json::to_vec(&catalog).unwrap()).unwrap();
        let config_path = directory.join("sources.json");
        let config = serde_json::json!({
            "version": 2,
            "plugin_host": "plugin-host",
            "plugin_catalog": "plugins.json",
            "sources": [{
                "plugin_id": "example.rust-pi-harness",
                "source_root": "sessions",
                "source_id": "harness.pi"
            }]
        });
        std::fs::write(&config_path, serde_json::to_vec(&config).unwrap()).unwrap();

        let loaded = load_collection_config(&config_path).unwrap();
        assert_eq!(loaded.sources.len(), 1);
        assert_eq!(
            loaded.sources[0].adapter,
            std::fs::canonicalize(&adapter).unwrap()
        );
        assert_eq!(
            loaded.sources[0].artifact_sha256.as_deref(),
            Some("2de1f3a1752dc35308e48cde8ee2e146620d022fa0974ffbd4acf078bcb665f0")
        );
        assert_eq!(loaded.sources[0].features.as_ref().unwrap().len(), 2);
        assert_eq!(
            loaded.sources[0].observation_format,
            ObservationFormat::default()
        );

        let db = directory.join("should-not-open.sqlite");
        let options = ConfiguredCollectOptions {
            config: config_path.clone(),
            db: db.clone(),
            watch_interval: None,
        };

        let unknown_plugin = serde_json::json!({
            "version": 2,
            "plugin_host": "plugin-host",
            "plugin_catalog": "plugins.json",
            "sources": [{"plugin_id":"example.unknown","source_root":"sessions","source_id":"harness.unknown"}]
        });
        std::fs::write(&config_path, serde_json::to_vec(&unknown_plugin).unwrap()).unwrap();
        assert!(
            load_collection_config(&config_path)
                .unwrap_err()
                .contains("not present")
        );
        assert!(ConfiguredCollector::open(&options).is_err());
        assert!(
            !db.exists(),
            "invalid plugin selection must fail before opening the store"
        );

        std::fs::write(&config_path, serde_json::to_vec(&config).unwrap()).unwrap();
        let duplicate_catalog = serde_json::json!({
            "version": 1,
            "plugins": [catalog["plugins"][0].clone(), catalog["plugins"][0].clone()]
        });
        std::fs::write(
            &catalog_path,
            serde_json::to_vec(&duplicate_catalog).unwrap(),
        )
        .unwrap();
        assert!(
            load_collection_config(&config_path)
                .unwrap_err()
                .contains("duplicate plugin IDs")
        );
        std::fs::write(&catalog_path, serde_json::to_vec(&catalog).unwrap()).unwrap();
        std::fs::write(&adapter, b"tampered-adapter").unwrap();
        assert!(
            load_collection_config(&config_path)
                .unwrap_err()
                .contains("hash mismatch")
        );
        assert!(ConfiguredCollector::open(&options).is_err());
        assert!(
            !db.exists(),
            "tampered adapter must fail before opening the store"
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn app_composes_harness_capability_and_generic_pane_without_kernel_access() {
        let mut app = AgenturmApp::empty_composition();
        app.register_harness(
            ExtensionId::parse("harness.fixture").unwrap(),
            FixtureHarness,
        )
        .unwrap();
        app.register_capability(
            ExtensionId::parse("capability.activity-count").unwrap(),
            ActivityCount,
        )
        .unwrap();
        app.register_ui_contribution(ExtensionId::parse("pane.activity").unwrap(), ActivityPane)
            .unwrap();

        let snapshot = app.refresh();

        assert_eq!(snapshot.observations.len(), 1);
        assert_eq!(
            snapshot.metrics[&ExtensionId::parse("capability.activity-count").unwrap()][0].value,
            "1"
        );
        assert_eq!(
            snapshot.panes[&ExtensionId::parse("pane.activity").unwrap()].rows[0].value,
            "1"
        );
    }

    #[test]
    fn default_finding_capture_access_reports_unavailable_not_permission_denied() {
        assert_eq!(
            default_finding_capture_access(true),
            findings::FindingCaptureAccess::Allowed
        );
        assert_eq!(
            default_finding_capture_access(false),
            findings::FindingCaptureAccess::Unavailable
        );
    }

    #[test]
    fn reviewed_state_persists_and_resurfaces_on_exact_new_outcomes() {
        use agenturm_kernel::ObservationIdentity;
        use std::sync::atomic::AtomicBool;

        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "agenturm-reviewed-resurface-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir(&root).unwrap();
        let db = root.join("history.sqlite");
        let source = "harness.synthetic-reviewed";
        let session_id = "reviewed-session";
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64;

        let lifecycle = |event: &str,
                         session: &str,
                         turn: &str,
                         worker: Option<&str>,
                         at: u64,
                         state: &str,
                         reason: Option<&str>| {
            let mut identity = ObservationIdentity::session(session);
            identity.turn_id = Some(turn.into());
            identity.worker_id = worker.map(str::to_owned);
            Observation {
                harness_id: ExtensionId::parse(source).unwrap(),
                event_id: event.into(),
                revision: 0,
                identity,
                observed_at_unix_ns: at,
                kind: ObservationKind::Lifecycle {
                    state: state.into(),
                    reason_code: reason.map(str::to_owned),
                },
            }
        };
        let cursor = std::cell::RefCell::new(Option::<String>::None);
        let commit = |batch: &str, rows: &[Observation]| {
            let expected = cursor.borrow().clone();
            let mut writer = Store::open_collector(&db).unwrap();
            ObservationStore::commit(&mut writer, source, expected.as_deref(), batch, rows)
                .unwrap();
            *cursor.borrow_mut() = Some(batch.to_owned());
        };
        let load = || {
            let store = Store::open_read_only(&db).unwrap();
            let catalog = load_session_catalog(&store, &db, None).unwrap();
            let row = catalog
                .sessions
                .iter()
                .find(|row| row.harness_id == source && row.session_id == session_id)
                .cloned()
                .expect("reviewed session present");
            (store, catalog, row)
        };
        let mark = |session: &agenturm_ui::RecordedSession| {
            let mut app = AgenturmApp::empty_composition();
            let response = workspace_response(
                &mut app,
                &Store::open_read_only(&db).unwrap(),
                &db,
                WorkspaceRequest::MarkReviewed(session.clone()),
                || None,
                &AtomicBool::new(false),
            )
            .unwrap();
            assert!(matches!(response, WorkspaceResponse::ReviewSaved));
        };

        commit(
            "initial-failure",
            &[lifecycle(
                "turn-1-failed",
                session_id,
                "turn-1",
                None,
                now,
                "failed",
                Some("synthetic_failure"),
            )],
        );
        let (_store, _catalog, row) = load();
        assert!(row.review_status_known);
        assert!(!row.reviewed);
        assert_eq!(row.state.as_deref(), Some("failed"));
        assert_eq!(row.reason.as_deref(), Some("synthetic_failure"));
        assert_eq!(row.turn_id.as_deref(), Some("turn-1"));
        let review = row.home_evidence.review.as_deref().expect("failure review");
        assert_eq!(review.turn.turn_id, "turn-1");
        let before_lifecycle = agenturm_ui::lifecycle::assess_session(&row);
        let before_outcome = agenturm_ui::outcome::agent_outcome(&row);
        let marked_version = row.review_version;

        mark(&row);
        let (_store, _catalog, reloaded) = load();
        assert!(reloaded.reviewed, "reload preserves reviewed state");
        assert!(reloaded.review_status_known);
        assert_eq!(reloaded.state, row.state);
        assert_eq!(reloaded.reason, row.reason);
        assert_eq!(reloaded.turn_id, row.turn_id);
        assert_eq!(reloaded.worker_id, row.worker_id);
        assert_eq!(reloaded.updated_at_unix_ns, row.updated_at_unix_ns);
        assert_eq!(
            agenturm_ui::lifecycle::assess_session(&reloaded),
            before_lifecycle
        );
        let marked_outcome = agenturm_ui::outcome::agent_outcome(&reloaded);
        assert_eq!(marked_outcome.condition, before_outcome.condition);
        assert_eq!(marked_outcome.detail, before_outcome.detail);
        assert_eq!(reloaded.review_version, marked_version);
        let (_store, _catalog, unchanged) = load();
        assert!(unchanged.reviewed);
        assert!(agenturm_ui::reviewed::resurface(&reloaded, &unchanged).is_none());

        commit(
            "new-failure",
            &[lifecycle(
                "turn-2-failed",
                session_id,
                "turn-2",
                None,
                now + 1_000_000,
                "failed",
                Some("new_failure"),
            )],
        );
        let (_store, _catalog, resurfaced) = load();
        assert!(!resurfaced.reviewed, "new failure resurfaces reviewed work");
        assert!(resurfaced.review_version.receipt_sequence >= marked_version.receipt_sequence);
        assert_ne!(resurfaced.review_version, marked_version);
        assert_eq!(resurfaced.state.as_deref(), Some("failed"));
        assert_eq!(resurfaced.reason.as_deref(), Some("new_failure"));
        assert_eq!(resurfaced.turn_id.as_deref(), Some("turn-2"));
        let review = resurfaced
            .home_evidence
            .review
            .as_deref()
            .expect("new failure review target");
        assert_eq!(review.turn.turn_id, "turn-2");
        let transition = agenturm_ui::reviewed::resurface(&reloaded, &resurfaced)
            .expect("new failure transition");
        assert_eq!(
            transition.cause,
            agenturm_ui::reviewed::ResurfaceCause::NewFailure
        );
        assert_eq!(transition.identity.turn_id.as_deref(), Some("turn-2"));
        assert_eq!(
            agenturm_ui::lifecycle::assess_session(&resurfaced).state,
            agenturm_ui::lifecycle::LifecycleState::Failed
        );
        let catalog = agenturm_ui::reviewed::resurface_catalog(
            std::slice::from_ref(&reloaded),
            std::slice::from_ref(&resurfaced),
        );
        assert_eq!(catalog.len(), 1);
        assert_eq!(catalog[0].identity.turn_id.as_deref(), Some("turn-2"));

        mark(&resurfaced);
        let (_store, _catalog, after_failure_mark) = load();
        assert!(after_failure_mark.reviewed);
        assert_eq!(after_failure_mark.turn_id.as_deref(), Some("turn-2"));

        commit(
            "new-completion",
            &[lifecycle(
                "turn-3-completed",
                session_id,
                "turn-3",
                None,
                now + 2_000_000,
                "completed",
                None,
            )],
        );
        let (_store, _catalog, completed) = load();
        assert!(!completed.reviewed, "meaningful new outcome resurfaces");
        assert_eq!(completed.state.as_deref(), Some("completed"));
        assert_eq!(completed.turn_id.as_deref(), Some("turn-3"));
        let transition = agenturm_ui::reviewed::resurface(&after_failure_mark, &completed)
            .expect("new completion transition");
        assert_eq!(
            transition.cause,
            agenturm_ui::reviewed::ResurfaceCause::NewCompletion
        );
        assert_eq!(transition.identity.turn_id.as_deref(), Some("turn-3"));
        mark(&completed);
        let (_store, _catalog, completed_marked) = load();
        assert!(completed_marked.reviewed);
        assert_eq!(completed_marked.turn_id.as_deref(), Some("turn-3"));

        // A new unrelated session changes the global read snapshot but not this
        // session's evidence receipt; reviewed work must stay acknowledged.
        let mut unrelated_identity = ObservationIdentity::session("other-session");
        unrelated_identity.turn_id = Some("other-turn".into());
        let unrelated = Observation {
            harness_id: ExtensionId::parse(source).unwrap(),
            event_id: "unrelated-activity".into(),
            revision: 0,
            identity: unrelated_identity,
            observed_at_unix_ns: now + 3_000_000,
            kind: ObservationKind::Activity {
                category: "unrelated".into(),
            },
        };
        commit("unrelated-session", &[unrelated]);
        let (_store, _catalog, after_unrelated) = load();
        assert!(
            after_unrelated.reviewed,
            "unchanged target evidence stays reviewed"
        );
        assert_ne!(after_unrelated.snapshot_id, completed_marked.snapshot_id);
        assert_eq!(
            after_unrelated.review_version,
            completed_marked.review_version
        );
        assert!(agenturm_ui::reviewed::resurface(&completed_marked, &after_unrelated).is_none());

        // A delegated worker failure in the same session advances the receipt
        // and resurfaces with the exact worker/turn identity.
        commit(
            "worker-failure",
            &[lifecycle(
                "worker-turn-failed",
                session_id,
                "worker-turn-4",
                Some("worker-1"),
                now + 4_000_000,
                "failed",
                Some("synthetic_worker_failure"),
            )],
        );
        let (_store, _catalog, worker_failure) = load();
        assert!(!worker_failure.reviewed);
        assert_eq!(worker_failure.worker_failures.len(), 1);
        assert_eq!(worker_failure.worker_failures[0].worker_id, "worker-1");
        assert_eq!(
            worker_failure.worker_failures[0].turn_id.as_deref(),
            Some("worker-turn-4")
        );
        let review = worker_failure
            .home_evidence
            .review
            .as_deref()
            .expect("worker failure review target");
        assert_eq!(review.turn.worker_id.as_deref(), Some("worker-1"));
        assert_eq!(review.turn.turn_id, "worker-turn-4");
        let transition = agenturm_ui::reviewed::resurface(&after_unrelated, &worker_failure)
            .expect("worker failure transition");
        assert_eq!(
            transition.cause,
            agenturm_ui::reviewed::ResurfaceCause::NewWorkerFailure
        );
        assert_eq!(transition.identity.worker_id.as_deref(), Some("worker-1"));
        assert_eq!(
            transition.identity.turn_id.as_deref(),
            Some("worker-turn-4")
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn default_composition_registers_a_data_only_overview() {
        let mut app = AgenturmApp::default_composition();
        let snapshot = app.refresh();
        let pane = &snapshot.panes[&ExtensionId::parse("pane.overview").unwrap()];
        assert_eq!(pane.title, "Overview");
        assert_eq!(pane.rows[0].value, "0");
        let metrics = &snapshot.metrics[&ExtensionId::parse("capability.overview").unwrap()];
        assert_eq!(metrics[0].label, "Usage events with reported totals");
        assert_eq!(metrics[0].value, "0 / 0");
    }
}
