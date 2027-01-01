//! Keyboard-first lists and editors for actions owned by the application.

use super::*;
use crate::workspace::review_visibility::{ReviewComposer, ReviewExcerptChoice};
use crate::workspace::{RecordedSession, ReviewVersion, command_center};
use agenturm_kernel::ReadSnapshot;
use agenturm_kernel::workflow_alerts::WorkflowAlertPage;
use agenturm_kernel::workflow_notifications::{
    WorkflowDelivery, WorkflowDeliveryState, WorkflowNotificationAuthority,
    WorkflowNotificationPolicy, WorkflowPolicyChange,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkAnchor {
    pub source: String,
    pub session: String,
    pub worker: Option<String>,
    pub turn: Option<String>,
}

impl From<&RecordedSession> for WorkAnchor {
    fn from(session: &RecordedSession) -> Self {
        Self {
            source: session.harness_id.clone(),
            session: session.session_id.clone(),
            worker: session.worker_id.clone(),
            turn: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct TaskEntry {
    pub id: u64,
    pub revision: u64,
    pub anchor: Option<WorkAnchor>,
    pub title: String,
    pub note: String,
    pub completed: bool,
    pub workspace_directory: Option<String>,
}

#[derive(Clone, Debug)]
pub struct HandoffEntry {
    pub id: u64,
    pub from: WorkAnchor,
    pub to: WorkAnchor,
    pub from_project: Option<String>,
    pub to_project: Option<String>,
    pub note: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RequestEntry {
    pub owner: WorkAnchor,
    pub event_id: String,
    pub revision: u32,
    pub timestamp: u64,
    pub reason: String,
    pub kind: Option<agenturm_kernel::native_review::NativeRequestKind>,
    /// Optional action text already permitted for display by the host.
    pub command: Option<Box<str>>,
    pub seen: bool,
    pub proof: RequestProof,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RequestActions {
    pub locate: bool,
    pub copy_resume: bool,
    pub launch_label: Option<String>,
}

/// A source-scoped read of a previously opened request, distinct from the
/// original occurrence and from any terminal-control permission.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RequestLiveStatus {
    Pending,
    Working,
    ForReview,
    Resolved,
    ClosedUnobserved,
    Incomplete,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RequestProof {
    pub snapshot_id: agenturm_kernel::ReadSnapshot,
    pub history_identity: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PromptEntry {
    pub anchor: WorkAnchor,
    pub event_id: String,
    pub revision: u32,
    pub timestamp: u64,
    pub snapshot_id: Option<ReadSnapshot>,
    pub history_identity: Option<String>,
}

/// Cursor and proof for paging only within one retained prompt window.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PromptHistoryCursor {
    pub timestamp: u64,
    pub event_id: String,
    pub snapshot_id: ReadSnapshot,
    pub history_identity: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PromptAvailability {
    Available,
    MissingIdentity,
    Denied(String),
    Unavailable(String),
    Stale(String),
}

#[derive(Clone, Debug)]
pub struct PromptHistoryPage {
    pub anchor: WorkAnchor,
    pub entries: Vec<PromptEntry>,
    pub retained: usize,
    pub retained_cap: usize,
    pub limited: bool,
    pub older: Option<PromptHistoryCursor>,
    pub availability: PromptAvailability,
}

/// Whether an explicit completion boundary closed the selected assistant reply.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReplyFinality {
    Complete,
    Latest,
}

/// Exact selected visible assistant reply used to open the reused reader.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReplyEntry {
    pub anchor: WorkAnchor,
    pub event_id: String,
    pub revision: u32,
    pub timestamp: u64,
    pub snapshot_id: Option<ReadSnapshot>,
    pub history_identity: Option<String>,
    pub finality: ReplyFinality,
}

/// Which part of the focused conversation excerpt a bounded row represents.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConversationPartKind {
    Request,
    LatestInstruction,
    PendingQuestion,
    Reply,
}

/// Independent user/assistant disclosure state for one exact conversation part.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConversationPartState {
    Available,
    PermissionRequired(String),
    Denied(String),
    Unavailable(String),
    Stale(String),
}

/// One bounded conversation excerpt. Private bodies exist only in `excerpt`
/// when `state` is Available and the exact source proof succeeded.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConversationPart {
    pub kind: ConversationPartKind,
    pub event_id: String,
    pub revision: u32,
    pub turn_id: String,
    pub timestamp: u64,
    pub finality: Option<ReplyFinality>,
    pub excerpt: Option<String>,
    pub state: ConversationPartState,
}

/// Exact source-scoped authority that makes one separately authorized assistant
/// reply readable, what that approval permits, and how to revoke it. The UI
/// never infers this from prompt access or a provider name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConversationAccess {
    pub source_id: String,
    pub content_kind: String,
    pub source_label: String,
    pub permits: String,
    pub revoke_hint: String,
    pub grant_hint: String,
    pub can_grant: bool,
    pub granted: bool,
}

/// Bounded selected-turn excerpt delivered asynchronously for the Overview.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConversationPage {
    pub anchor: WorkAnchor,
    pub snapshot_id: ReadSnapshot,
    pub request_generation: u64,
    pub history_identity: Option<String>,
    pub access: Option<ConversationAccess>,
    pub request: Option<ConversationPart>,
    pub latest_instruction: Option<ConversationPart>,
    pub pending_question: Option<ConversationPart>,
    pub reply: Option<ConversationPart>,
    pub reply_entry: Option<ReplyEntry>,
    pub truncated: bool,
    pub notice: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OperationDetailEntry {
    pub kind: OperationDetailKind,
    pub source_id: String,
    pub session_id: String,
    /// Exact worker selector: `None` is the main agent only, never all
    /// workers. Worker occurrences reveal only through this exact proof.
    pub worker_id: Option<String>,
    pub turn_id: String,
    pub event_id: String,
    pub revision: u32,
    pub operation_id: String,
    pub label: String,
}

/// An edit selected from a retained, snapshot-pinned session Review.
#[derive(Clone, Debug)]
pub struct ReviewEditSelection {
    pub operation: OperationDetailEntry,
    pub snapshot_id: ReadSnapshot,
    pub history_identity: String,
}

/// Exact metadata for a producer-captured span text request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TelemetrySpanEntry {
    pub history_identity: String,
    pub source_id: ExtensionId,
    pub native_source_id: Option<String>,
    pub trace_id: String,
    pub span_id: String,
    pub session_id: String,
    pub turn_id: Option<String>,
    pub worker_id: Option<String>,
    pub snapshot_id: agenturm_kernel::ReadSnapshot,
}

impl TelemetrySpanEntry {
    pub fn from_observation(
        row: &agenturm_kernel::Observation,
        snapshot_id: ReadSnapshot,
        history_identity: &str,
    ) -> Option<Self> {
        let agenturm_kernel::ObservationKind::TraceSpan(span) = &row.kind else {
            return None;
        };
        // The captured-text vault accepts only these canonical revision-zero
        // span receipts. A metadata correction cannot select the older body.
        if row.revision != 0
            || row.identity.operation_id.is_some()
            || row.event_id != format!("otlp:{}:{}", span.trace_id, span.span_id)
        {
            return None;
        }
        Some(Self {
            history_identity: history_identity.to_owned(),
            source_id: row.harness_id.clone(),
            native_source_id: span.target_source_id.clone(),
            trace_id: span.trace_id.clone(),
            span_id: span.span_id.clone(),
            session_id: row.identity.session_id.clone()?,
            turn_id: row.identity.turn_id.clone(),
            worker_id: row.identity.worker_id.clone(),
            snapshot_id,
        })
    }
}

/// Body-free identity of a single producer-captured log record.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TelemetryLogEntry {
    pub history_identity: String,
    pub source_id: ExtensionId,
    pub native_source_id: Option<ExtensionId>,
    pub event_id: String,
    pub revision: u32,
    pub observed_at_unix_ns: u64,
    pub identity: agenturm_kernel::ObservationIdentity,
    pub snapshot_id: ReadSnapshot,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OperationDetailKind {
    Mcp,
    Edit,
    Command,
}

/// The exact review document the shell asks the app to render. The app owns
/// receipt composition; the shell never reconstructs captured or provider text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReviewFormat {
    Text,
    Markdown,
    Json,
    Html,
}

impl ReviewFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Markdown => "markdown",
            Self::Json => "json",
            Self::Html => "html",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewDocumentRequest {
    pub query: PinnedReviewQuery,
    pub format: ReviewFormat,
    pub directory: Option<String>,
}

/// Identity of the exact loaded Review page, not a request for latest evidence.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PinnedReviewQuery {
    pub anchor: WorkAnchor,
    pub snapshot_id: ReadSnapshot,
    pub history_identity: String,
    pub version: Option<ReviewVersion>,
    pub before: Option<agenturm_kernel::ObservationPosition>,
    pub include_reviews: bool,
    /// Session Review contains all recorded workers; turn Review is exact.
    pub all_workers: bool,
    pub events: Vec<agenturm_kernel::ObservationPosition>,
}

/// One recorded check, edit or error the receipt exposes for a task draft.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewExcerpt {
    pub kind: String,
    pub label: String,
    pub source: String,
}

pub struct PromptDelivery {
    buffer: Vec<u8>,
    frames: mpsc::Sender<Vec<u8>>,
    acknowledgement: mpsc::Receiver<()>,
    active: Arc<Mutex<bool>>,
    guarded_active: Arc<AtomicBool>,
    requires_acknowledgement: bool,
}

pub(super) struct PromptReceiver {
    pub(super) frames: mpsc::Receiver<Vec<u8>>,
    pub(super) acknowledgement: mpsc::Sender<()>,
    pub(super) active: Arc<Mutex<bool>>,
    pub(super) guarded_active: Arc<AtomicBool>,
    pub(super) kind: PromptKind,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PromptKind {
    User,
    AgentReply,
    Mcp,
    Edit,
    Command,
    Telemetry,
    TelemetryLog,
    Evaluation,
    Investigation,
    LegacyReview,
    LegacyFinding,
}

impl PromptKind {
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::User => "User prompt",
            Self::AgentReply => "Agent reply",
            Self::Mcp => "Granted MCP payload",
            Self::Edit => "Granted file edit",
            Self::Command => "Granted command invocation",
            Self::Telemetry => "Producer-captured text",
            Self::TelemetryLog => "Producer-captured log text",
            Self::Evaluation => "Imported evaluation text",
            Self::Investigation => "Verified source evidence",
            Self::LegacyReview => "Python receiver · verified Review",
            Self::LegacyFinding => "Python receiver · verified finding source",
        }
    }
}

pub(super) fn prompt_channel(kind: PromptKind) -> (PromptDelivery, PromptReceiver) {
    let (frames, received) = mpsc::channel();
    let (acknowledgement, ack) = mpsc::channel();
    let active = Arc::new(Mutex::new(true));
    let guarded_active = Arc::new(AtomicBool::new(true));
    (
        PromptDelivery {
            buffer: Vec::new(),
            frames,
            acknowledgement: ack,
            active: Arc::clone(&active),
            guarded_active: Arc::clone(&guarded_active),
            requires_acknowledgement: kind != PromptKind::User,
        },
        PromptReceiver {
            frames: received,
            acknowledgement,
            active,
            guarded_active,
            kind,
        },
    )
}

impl PromptDelivery {
    /// Deliver one guarded private-payload frame after rechecking revocable
    /// authority through the terminal's redaction acknowledgement. Local user
    /// prompts take the unguarded immediate-delivery path. Each verification
    /// callback must honor the supplied absolute deadline.
    pub fn flush_guarded(
        &mut self,
        mut verify: impl FnMut(Instant) -> Result<(), String>,
    ) -> Result<(), String> {
        if !self.requires_acknowledgement {
            return self
                .frames
                .send(std::mem::take(&mut self.buffer))
                .map_err(|_| "Private content window closed".into());
        }
        const INTERVAL: Duration = Duration::from_secs(1);
        const CHECK_LIMIT: Duration = Duration::from_millis(750);
        const DISPLAY_LIMIT: Duration = Duration::from_secs(30);
        const UNCONFIRMED: &str = "Private Review redaction was not acknowledged";
        if let Err(error) = verify(Instant::now() + CHECK_LIMIT) {
            self.buffer.clear();
            self.close_guard();
            return Err(error);
        }
        self.frames
            .send(std::mem::take(&mut self.buffer))
            .map_err(|_| "Private Review window closed")?;
        let deadline = Instant::now() + DISPLAY_LIMIT;
        loop {
            let now = Instant::now();
            match self
                .acknowledgement
                .recv_timeout(deadline.saturating_duration_since(now).min(INTERVAL))
            {
                Ok(()) => return Ok(()),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.close_guard();
                    return Err(UNCONFIRMED.into());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            let now = Instant::now();
            let verified = if now < deadline {
                verify((now + CHECK_LIMIT).min(deadline))
            } else {
                Err(UNCONFIRMED.into())
            };
            if let Err(error) = verified {
                self.close_guard();
                self.acknowledgement
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .map_err(|_| UNCONFIRMED.to_owned())?;
                return Err(error);
            }
        }
    }

    fn close_guard(&self) {
        self.guarded_active.store(false, Ordering::Release);
    }
}

impl io::Write for PromptDelivery {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > 16384usize.saturating_sub(self.buffer.len()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "prompt delivery exceeded its bound",
            ));
        }
        self.buffer.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.frames
            .send(std::mem::take(&mut self.buffer))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "prompt window closed"))?;
        if !self.requires_acknowledgement {
            return Ok(());
        }
        if self
            .acknowledgement
            .recv_timeout(Duration::from_secs(30))
            .is_ok()
        {
            return Ok(());
        }
        let mut active = self
            .active
            .lock()
            .map_err(|_| io::Error::other("prompt guard unavailable"))?;
        *active = false;
        self.acknowledgement.try_recv().map_err(|_| {
            io::Error::new(io::ErrorKind::TimedOut, "prompt display was not confirmed")
        })
    }
}

pub(crate) mod evaluation;
mod host;
pub(crate) mod investigation;
pub(crate) mod storage_settings;
mod workflow_alerts;
pub(crate) mod workflow_resume;
mod workflow_settings;
use workflow_resume::WorkflowResume;

pub enum WorkCommand {
    Investigate(Box<investigation::InvestigationRead>),
    InvestigationTurns {
        owner: WorkAnchor,
        snapshot_id: ReadSnapshot,
        history_identity: Option<String>,
        selected_history: Option<investigation::SelectedHistory>,
        before: Option<agenturm_kernel::ObservationPosition>,
    },
    RevealInvestigation {
        reference: String,
        history_identity: Option<String>,
        delivery: PromptDelivery,
    },
    ExportView {
        document: crate::LoadedView,
        directory: String,
    },
    Evaluations(Box<evaluation::EvaluationRead>),
    HostHistory(Option<agenturm_kernel::ObservationPosition>),
    HostNow,
    ReviewNotes(RecordedSession),
    SaveReviewNote {
        session: RecordedSession,
        note: String,
    },
    ReviewReceipt(Box<ReviewDocumentRequest>),
    ReviewExcerpts(PinnedReviewQuery),
    DraftReviewTask {
        anchor: WorkAnchor,
        title: String,
        note: String,
    },
    Tasks(Option<u64>),
    Handoffs(Option<u64>),
    SaveTask {
        id: Option<u64>,
        revision: Option<u64>,
        anchor: Option<WorkAnchor>,
        title: String,
        note: String,
    },
    CompleteTask {
        id: u64,
        revision: u64,
        completed: bool,
    },
    TaskLinks(u64),
    TaskBrief(u64),
    SaveTaskBrief {
        id: u64,
        expected_revision: Option<u64>,
        intent: String,
        acceptance_criteria: String,
        constraints: String,
        open_questions: String,
        next_action: String,
    },
    TaskDecisions(u64),
    AddTaskDecision {
        id: u64,
        expected_revision: Option<u64>,
        kind: String,
        text: String,
        rationale: String,
        scope: String,
        supersedes_id: Option<u64>,
    },
    PreviewHandoff {
        id: u64,
        format: String,
    },
    ExportHandoffAs {
        id: u64,
        directory: String,
    },
    LinkTask {
        id: u64,
        anchor: WorkAnchor,
    },
    UnlinkTask {
        id: u64,
        anchor: WorkAnchor,
    },
    TaskWorkspace(u64),
    CaptureWorkspace {
        id: u64,
        directory: String,
    },
    DeleteTask(u64),
    DeleteHandoff(u64),
    ExportHandoff(u64),
    SaveHandoff {
        id: Option<u64>,
        from: WorkAnchor,
        to: WorkAnchor,
        note: String,
    },
    Workflow,
    WorkflowAlerts,
    WorkflowSettings,
    ChangeWorkflowSettings {
        authority: WorkflowNotificationAuthority,
        expected_revision: u64,
        change: WorkflowPolicyChange,
    },
    StorageSettings(storage_settings::StorageSettingsQuery),
    PreviewStorageCleanup(storage_settings::StorageCleanupQuery),
    ChangeStorageProfile {
        scope: String,
        expected_policy: storage_settings::StoragePolicyStamp,
        expected_saved_preferences: storage_settings::StorageSavedPreferences,
        profile: storage_settings::StorageProfileKind,
    },
    RetryWorkflow {
        authority: WorkflowNotificationAuthority,
        key: [u8; 32],
        expected_revision: u64,
        expected_attempt: u64,
    },
    RequestActions(Box<RequestEntry>),
    RequestStatus(Box<RequestEntry>),
    WorkflowResume(RequestEntry),
    SessionAttention(RecordedSession),
    Seen(RequestEntry),
    Locate(RequestEntry),
    Prompts(WorkAnchor),
    PromptPage {
        anchor: WorkAnchor,
        before: Option<PromptHistoryCursor>,
    },
    RevealPrompt(Box<PromptEntry>, PromptDelivery),
    /// Read bounded request/reply excerpts for the exact selected session
    /// snapshot without blocking navigation. Never creates or widens grants.
    Conversation {
        anchor: WorkAnchor,
        snapshot_id: ReadSnapshot,
        history_identity: Option<String>,
        request_generation: u64,
    },
    /// Read one selected visible assistant reply after separate approval.
    RevealReply(Box<ReplyEntry>, PromptDelivery),
    /// Explicitly approve or revoke the separate assistant-reply grant for one
    /// exact configured source. Never inferred from prompt access.
    SetAssistantReplyGrant {
        source_id: String,
        grant: bool,
    },
    RevealOperation(OperationDetailEntry, PromptDelivery),
    RevealReviewEdit(Box<ReviewEditSelection>, PromptDelivery),
    RevealChangeDiff {
        selection: Box<ReviewEditSelection>,
        selected_path: Option<String>,
        original_source_label: String,
    },
    RevealTelemetry(Box<TelemetrySpanEntry>, PromptDelivery),
    RevealTelemetryLog(Box<TelemetryLogEntry>, PromptDelivery),
    RevealEvalDetail(Box<evaluation::EvaluationDetailEntry>, PromptDelivery),
    RevealFailedEvalFinding {
        detail: Box<evaluation::EvaluationDetailEntry>,
        history_identity: String,
        evidence_snapshot: ReadSnapshot,
        delivery: PromptDelivery,
    },
}

pub struct ReviewNoteEntry {
    pub version: ReviewVersion,
    pub read_incarnation: Option<agenturm_kernel::ReadIncarnation>,
    pub note: String,
}

/// A same-user host capture or a retained sample from an authorized reader.
pub struct CurrentHostSample {
    pub captured_at_unix_ns: u64,
    /// The retained source, when this sample was read from a receiver.
    pub recorded_source: Option<agenturm_kernel::ExtensionId>,
    pub sample: agenturm_kernel::HostSample,
}

fn delivery_label(state: WorkflowDeliveryState) -> &'static str {
    match state {
        WorkflowDeliveryState::Claimed => "Claimed",
        WorkflowDeliveryState::Delivered => "Delivered",
        WorkflowDeliveryState::Failed => "Failed",
        WorkflowDeliveryState::Unavailable => "Unavailable",
        WorkflowDeliveryState::Uncertain => "Uncertain",
    }
}

fn retry_command(delivery: &WorkflowDelivery) -> Option<WorkCommand> {
    delivery
        .state
        .retryable()
        .then(|| WorkCommand::RetryWorkflow {
            authority: delivery.authority.clone(),
            key: delivery.key,
            expected_revision: delivery.policy_revision,
            expected_attempt: delivery.attempt,
        })
}

fn replace_delivery_state(stored: &mut WorkflowDelivery, updated: &WorkflowDelivery) -> bool {
    if stored.authority != updated.authority
        || stored.key != updated.key
        || stored.policy_revision != updated.policy_revision
        || stored.attempt.checked_add(1) != Some(updated.attempt)
        || !stored.state.retryable()
    {
        return false;
    }
    stored.attempt = updated.attempt;
    stored.state = updated.state;
    true
}

pub struct WorkflowAlertInbox {
    pub page: WorkflowAlertPage,
    pub deliveries: Vec<(String, WorkflowDelivery)>,
}

pub enum WorkResult {
    Investigation(Box<investigation::InvestigationPage>),
    InvestigationTurns {
        turns: Vec<RecordedTurn>,
        has_more: bool,
        next_before: Option<agenturm_kernel::ObservationPosition>,
    },
    Evaluations(Box<evaluation::EvaluationPage>),
    HostHistory(agenturm_kernel::ObservationPage),
    HostInventory(agenturm_kernel::ObservationPage),
    HostNow(Option<Box<CurrentHostSample>>),
    ReviewNotes {
        session: RecordedSession,
        items: Vec<ReviewNoteEntry>,
    },
    ReviewDocument {
        title: String,
        text: String,
        scope: String,
    },
    ChangeDiff {
        title: String,
        lines: Vec<String>,
    },
    ReviewExcerpts {
        anchor: WorkAnchor,
        items: Vec<ReviewExcerpt>,
    },
    TaskDraft {
        id: Option<u64>,
        revision: Option<u64>,
        anchor: Option<WorkAnchor>,
        title: String,
        note: String,
    },
    Tasks {
        items: Vec<TaskEntry>,
        older: Option<u64>,
    },
    /// App page with the selected next step from each task brief. The
    /// workbench folds this into `Tasks` plus a local next-step map.
    TaskPage {
        items: Vec<TaskEntry>,
        older: Option<u64>,
        next_actions: Vec<(u64, String)>,
    },
    TaskLinks {
        id: u64,
        items: Vec<WorkAnchor>,
    },
    TaskBrief {
        id: u64,
        revision: Option<u64>,
        intent: String,
        acceptance_criteria: String,
        constraints: String,
        open_questions: String,
        next_action: String,
    },
    TaskDecisions {
        id: u64,
        revision: Option<u64>,
        items: Vec<TaskDecisionEntry>,
    },
    HandoffPreview {
        id: u64,
        format: String,
        text: String,
        from: WorkAnchor,
        from_project: Option<String>,
        to: WorkAnchor,
        to_project: Option<String>,
    },
    TaskWorkspace {
        root: String,
        head: String,
        summary: String,
    },
    Handoffs {
        items: Vec<HandoffEntry>,
        older: Option<u64>,
    },
    Workflow {
        items: Vec<RequestEntry>,
        partial: bool,
        deliveries: Vec<(RequestEntry, WorkflowDelivery)>,
    },
    WorkflowAlerts(Box<WorkflowAlertInbox>),
    WorkflowSettings {
        policy: Box<WorkflowNotificationPolicy>,
        authority: WorkflowNotificationAuthority,
    },
    StorageSettings {
        view: Box<storage_settings::StorageSettingsView>,
        expected_policy: Option<storage_settings::StoragePolicyStamp>,
        expected_saved_preferences: Option<storage_settings::StorageSavedPreferences>,
    },
    StorageCleanupPreview {
        scope: String,
        expected_policy: Option<storage_settings::StoragePolicyStamp>,
        result: Result<Box<storage_settings::StorageCleanupPreview>, String>,
    },
    StorageProfileChanged {
        scope: String,
        expected_policy: storage_settings::StoragePolicyStamp,
        expected_saved_preferences: storage_settings::StorageSavedPreferences,
        result: Result<Box<storage_settings::StorageSettingsView>, String>,
    },
    RequestActions {
        request: Box<RequestEntry>,
        actions: RequestActions,
    },
    RequestStatus {
        request: Box<RequestEntry>,
        watermark: Option<ReadSnapshot>,
        status: RequestLiveStatus,
    },
    WorkflowResume(Box<WorkflowResume>),
    WorkflowDeliveryUpdated(WorkflowDelivery),
    AttentionRequests(Vec<RequestEntry>),
    Prompts(Vec<PromptEntry>),
    PromptHistory(PromptHistoryPage),
    Conversation(Box<ConversationPage>),
    TelemetrySpans(Vec<TelemetrySpanEntry>),
    Seen(RequestEntry),
    Status(String),
}

enum Draft {
    ReviewNote {
        session: RecordedSession,
        note: String,
    },
    Task {
        id: Option<u64>,
        revision: Option<u64>,
        anchor: Option<WorkAnchor>,
        title: String,
        note: String,
        editing_note: bool,
    },
    Capture {
        id: u64,
        directory: String,
    },
    Delete {
        id: u64,
        handoff: bool,
        label: String,
    },
    Handoff {
        id: Option<u64>,
        from: WorkAnchor,
        to: WorkAnchor,
        from_project: Option<String>,
        to_project: Option<String>,
        note: String,
    },
}

impl Draft {
    fn authored(&self) -> Vec<String> {
        match self {
            Self::ReviewNote { note, .. } | Self::Handoff { note, .. } => vec![note.clone()],
            Self::Task { title, note, .. } => vec![title.clone(), note.clone()],
            Self::Capture { directory, .. } => vec![directory.clone()],
            Self::Delete { .. } => Vec::new(),
        }
    }
}

pub(super) enum WorkInput {
    Reveal(PromptEntry),
    OpenRequest(Box<RequestEntry>),
    RevealTelemetry(TelemetrySpanEntry),
    RevealEvaluation(evaluation::EvaluationDetailEntry),
    Copy(String),
    None,
    Back,
    Close,
    Command(WorkCommand),
}

struct EvaluationReturn {
    page: Box<evaluation::EvaluationPage>,
    cursor: ListState,
    scroll: u16,
}

/// One structured brief editor with the revision it was read at. Mirrors the
/// operator-authored task brief; no captured content is reconstructed.
#[derive(Clone, Debug)]
struct TaskBriefDraft {
    id: u64,
    revision: Option<u64>,
    fields: [String; 5],
    initial: [String; 5],
    active: usize,
    dirty_confirm: bool,
}

const BRIEF_LABELS: [&str; 5] = [
    "Intent",
    "Acceptance criteria",
    "Constraints",
    "Open questions",
    "Next action",
];

/// One decision version as presented by the app; prior versions stay visible.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TaskDecisionEntry {
    pub id: u64,
    pub kind: String,
    pub text: String,
    pub rationale: String,
    pub scope: String,
    pub supersedes: Option<u64>,
}

/// A decision version chooser with the exact revision it was read at.
#[derive(Clone)]
struct TaskDecisionView {
    id: u64,
    revision: Option<u64>,
    items: Vec<TaskDecisionEntry>,
    selected: usize,
}

/// A minimal decision draft. The operator authors the text; supersession keeps
/// prior versions and uses the read revision as the optimistic guard.
#[derive(Clone, Debug)]
struct DecisionDraft {
    id: u64,
    revision: Option<u64>,
    supersedes: Option<u64>,
    kind: String,
    field: usize,
    text: String,
    rationale: String,
    scope: String,
    initial: [String; 3],
    initial_kind: String,
    dirty_confirm: bool,
}

impl Workbench {
    fn task_page_filtered(&self, items: &[TaskEntry]) -> Vec<usize> {
        if !self.task_search.active() {
            return (0..items.len()).collect();
        }
        items
            .iter()
            .enumerate()
            .filter_map(|(index, task)| {
                let mut fields = vec![
                    task.title.clone(),
                    task.note.clone(),
                    task.id.to_string(),
                    format!("revision {}", task.revision),
                ];
                if let Some(anchor) = &task.anchor {
                    fields.push(anchor.source.clone());
                    fields.push(anchor.session.clone());
                    if let Some(worker) = &anchor.worker {
                        fields.push(worker.clone());
                    }
                    if let Some(turn) = &anchor.turn {
                        fields.push(turn.clone());
                    }
                }
                if let Some(directory) = &task.workspace_directory {
                    fields.push(directory.clone());
                }
                self.task_search
                    .matches(fields.iter().map(String::as_str))
                    .then_some(index)
            })
            .collect()
    }
}

pub(super) struct Workbench {
    data: WorkResult,
    cursor: ListState,
    draft: Option<Draft>,
    draft_initial: Option<Vec<String>>,
    draft_discard: bool,
    target: Option<WorkAnchor>,
    help: bool,
    review_note_scroll: u16,
    host_level: host::HostLevel,
    host_filter: crate::pane_filter::Filter,
    host_inspection: Option<crate::evidence_view::Inspection>,
    host_inspection_bounds: (usize, usize),
    evaluation_return: Option<EvaluationReturn>,
    resume_preview: Option<(Box<WorkflowResume>, String)>,
    storage_settings: Option<storage_settings::Settings>,
    workflow_settings: Option<workflow_settings::Settings>,
    workflow_alerts: Option<workflow_alerts::Alerts>,
    show_workflow_alerts: bool,
    review_document: Option<(String, String, String)>,
    review_excerpts: Option<(WorkAnchor, Vec<ReviewExcerpt>, ListState)>,
    review_composer: Option<ReviewComposer>,
    handoff_preview: Option<HandoffPreviewState>,
    task_search: crate::pane_filter::Filter,
    task_brief: Option<TaskBriefDraft>,
    task_decisions: Option<TaskDecisionView>,
    decision_draft: Option<DecisionDraft>,
    handoff_export: Option<HandoffExportForm>,
    task_next_actions: std::collections::BTreeMap<u64, String>,
    notice: Option<&'static str>,
}

struct HandoffPreviewState {
    id: u64,
    format: String,
    text: String,
    from: WorkAnchor,
    from_project: Option<String>,
    to: WorkAnchor,
    to_project: Option<String>,
}

struct HandoffExportForm {
    id: u64,
    format: String,
    directory: String,
    from: WorkAnchor,
    from_project: Option<String>,
    to: WorkAnchor,
    to_project: Option<String>,
    message: Option<&'static str>,
}

impl Workbench {
    pub(super) fn new(data: WorkResult, target: Option<WorkAnchor>) -> Self {
        let mut work = Self {
            data,
            cursor: ListState::default(),
            draft: None,
            draft_initial: None,
            draft_discard: false,
            target,
            help: false,
            review_note_scroll: 0,
            host_level: host::HostLevel::default(),
            host_filter: crate::pane_filter::Filter::default(),
            host_inspection: None,
            host_inspection_bounds: (1, 0),
            evaluation_return: None,
            resume_preview: None,
            storage_settings: None,
            workflow_settings: None,
            workflow_alerts: None,
            show_workflow_alerts: false,
            review_document: None,
            review_excerpts: None,
            review_composer: None,
            handoff_preview: None,
            task_search: crate::pane_filter::Filter::default(),
            task_brief: None,
            task_decisions: None,
            decision_draft: None,
            handoff_export: None,
            task_next_actions: std::collections::BTreeMap::new(),
            notice: None,
        };
        work.reset_cursor();
        if let WorkResult::StorageSettings { view, .. } = work.data {
            work.data = WorkResult::Status(String::new());
            work.storage_settings = Some(storage_settings::Settings::new(*view, true));
        } else if matches!(
            work.data,
            WorkResult::TaskDraft { .. }
                | WorkResult::TaskBrief { .. }
                | WorkResult::TaskDecisions { .. }
                | WorkResult::TaskPage { .. }
                | WorkResult::HandoffPreview { .. }
                | WorkResult::ReviewDocument { .. }
                | WorkResult::ReviewExcerpts { .. }
        ) {
            let data = std::mem::replace(&mut work.data, WorkResult::Status(String::new()));
            work.apply(data);
        }
        work
    }

    pub(super) fn apply(&mut self, data: WorkResult) {
        let plain_tasks = matches!(data, WorkResult::Tasks { .. });
        let mut next_actions_update = None;
        let data = match data {
            WorkResult::TaskPage {
                items,
                older,
                next_actions,
            } => {
                next_actions_update = Some(next_actions);
                WorkResult::Tasks { items, older }
            }
            WorkResult::ReviewDocument { title, text, scope } => {
                self.review_document = Some((title, text, scope));
                return;
            }
            WorkResult::Conversation(_) => {
                return;
            }
            WorkResult::ReviewExcerpts { anchor, items } => {
                // Ordinary retention UI keeps a human scope; exact service
                // keys stay out of excerpts and preview rows.
                let mut scope_parts = vec!["Selected session".to_owned()];
                if anchor.worker.is_some() {
                    scope_parts.push("worker scope".into());
                }
                if anchor.turn.is_some() {
                    scope_parts.push("exact turn".into());
                }
                scope_parts.push("loaded page excerpts".into());
                let scope = scope_parts.join(" · ");
                let choices = items
                    .iter()
                    .enumerate()
                    .map(|(index, item)| ReviewExcerptChoice {
                        id: format!("{index}:{}", item.source),
                        kind: item.kind.clone(),
                        label: item.label.clone(),
                        source: "recorded page evidence".into(),
                        protected: false,
                        authorized: true,
                    })
                    .collect();
                self.review_composer = Some(ReviewComposer::new(
                    scope,
                    String::new(),
                    Vec::new(),
                    choices,
                ));
                self.review_excerpts =
                    Some((anchor, items, ListState::default().with_selected(Some(0))));
                return;
            }
            WorkResult::TaskDraft {
                id,
                revision,
                anchor,
                title,
                note,
            } => {
                self.review_excerpts = None;
                self.review_composer = None;
                self.draft_initial = None;
                self.draft_discard = false;
                self.target = anchor.clone();
                self.data = WorkResult::Status(String::new());
                self.cursor = ListState::default();
                self.draft = Some(Draft::Task {
                    id,
                    revision,
                    anchor,
                    title,
                    note,
                    editing_note: false,
                });
                return;
            }
            WorkResult::TaskBrief {
                id,
                revision,
                intent,
                acceptance_criteria,
                constraints,
                open_questions,
                next_action,
            } => {
                let fields = [
                    intent,
                    acceptance_criteria,
                    constraints,
                    open_questions,
                    next_action,
                ];
                let initial = fields.clone();
                self.task_brief = Some(TaskBriefDraft {
                    id,
                    revision,
                    fields: initial.clone(),
                    initial,
                    active: 0,
                    dirty_confirm: false,
                });
                return;
            }
            WorkResult::TaskDecisions {
                id,
                revision,
                items,
            } => {
                self.decision_draft = None;
                self.task_decisions = Some(TaskDecisionView {
                    id,
                    revision,
                    selected: 0,
                    items,
                });
                return;
            }
            WorkResult::HandoffPreview {
                id,
                format,
                text,
                from,
                from_project,
                to,
                to_project,
            } => {
                self.handoff_preview = Some(HandoffPreviewState {
                    id,
                    format,
                    text,
                    from,
                    from_project,
                    to,
                    to_project,
                });
                return;
            }
            WorkResult::WorkflowSettings { policy, authority } => {
                if let Some(settings) = &mut self.workflow_settings {
                    settings.apply(policy, authority);
                } else {
                    self.workflow_settings =
                        Some(workflow_settings::Settings::new(policy, authority));
                }
                return;
            }
            WorkResult::StorageSettings {
                view,
                expected_policy,
                expected_saved_preferences,
            } => {
                if let Some(settings) = &mut self.storage_settings {
                    settings.apply_status(
                        *view,
                        expected_policy.as_ref(),
                        expected_saved_preferences.as_ref(),
                    );
                } else {
                    self.storage_settings = Some(storage_settings::Settings::new(*view, false));
                }
                return;
            }
            WorkResult::StorageCleanupPreview {
                scope,
                expected_policy,
                result,
            } => {
                if let Some(settings) = &mut self.storage_settings {
                    match result {
                        Ok(preview) => {
                            settings.apply_preview(&scope, expected_policy.as_ref(), *preview);
                        }
                        Err(reason) => {
                            settings.apply_preview_failed(&scope, expected_policy.as_ref(), reason);
                        }
                    }
                }
                return;
            }
            WorkResult::StorageProfileChanged {
                scope,
                expected_policy,
                expected_saved_preferences,
                result,
            } => {
                if let Some(settings) = &mut self.storage_settings {
                    settings.apply_profile_changed(
                        &scope,
                        Some(&expected_policy),
                        Some(&expected_saved_preferences),
                        result.map(|view| *view),
                    );
                }
                return;
            }
            WorkResult::WorkflowAlerts(inbox) => {
                if let Some(alerts) = &mut self.workflow_alerts {
                    alerts.apply(inbox);
                } else {
                    self.workflow_alerts = Some(workflow_alerts::Alerts::new(inbox));
                }
                self.show_workflow_alerts = true;
                return;
            }
            data => data,
        };
        if let Some(next_actions) = next_actions_update {
            self.task_next_actions = next_actions.into_iter().collect();
        } else if plain_tasks {
            self.task_next_actions.clear();
        }
        let previous = self.selected_task().map(|item| item.id);
        let selected_process = self.current_process_identity();
        let selected_host_stream = match &self.data {
            WorkResult::HostInventory(page) => self.cursor.selected().and_then(|selected| {
                page.observations
                    .iter()
                    .rev()
                    .nth(selected)
                    .map(|row| row.harness_id.clone())
            }),
            _ => None,
        };
        let selected_request = match &self.data {
            WorkResult::Workflow { items, .. } => self
                .cursor
                .selected()
                .and_then(|index| items.get(index))
                .map(|entry| (entry.owner.clone(), entry.event_id.clone(), entry.revision)),
            _ => None,
        };
        self.draft = None;
        self.draft_initial = None;
        self.draft_discard = false;
        self.resume_preview = None;
        let previous_data = std::mem::replace(&mut self.data, data);
        match (&self.data, previous_data) {
            (WorkResult::Evaluations(current), WorkResult::Evaluations(previous))
                if current.summary() =>
            {
                if !previous.summary() {
                    self.evaluation_return = Some(EvaluationReturn {
                        page: previous,
                        cursor: self.cursor,
                        scroll: self.review_note_scroll,
                    });
                }
            }
            _ => self.evaluation_return = None,
        }
        self.host_level = host::HostLevel::default();
        self.host_inspection = None;
        self.reset_cursor();
        if let (Some((source, boot_id, pid, start_ticks)), WorkResult::HostNow(Some(capture))) =
            (selected_process, &self.data)
            && capture.recorded_source == source
            && capture.sample.boot_id == boot_id
            && let Some(index) = host::current_indices(&capture.sample, &self.host_filter)
                .iter()
                .position(|&index| {
                    let process = &capture.sample.processes[index];
                    process.pid == pid && process.start_ticks == start_ticks
                })
        {
            self.cursor.select(Some(index));
        }
        if let (Some(source), WorkResult::HostInventory(page)) = (selected_host_stream, &self.data)
            && let Some(index) = page
                .observations
                .iter()
                .rev()
                .position(|row| row.harness_id == source)
        {
            self.cursor.select(Some(index));
        }
        if let (Some(id), WorkResult::Tasks { items, .. }) = (previous, &self.data)
            && let Some(index) = self
                .task_page_filtered(items)
                .iter()
                .position(|&index| items[index].id == id)
        {
            self.cursor.select(Some(index));
        }
        if let (Some((owner, event, revision)), WorkResult::Workflow { items, .. }) =
            (selected_request, &self.data)
            && let Some(index) = items.iter().position(|item| {
                item.owner == owner && item.event_id == event && item.revision == revision
            })
        {
            self.cursor.select(Some(index));
        }
    }

    /// This-view help lines for the shared `F1` overlay. The workbench keeps no
    /// second help table: it supplies only the exact current context.
    pub(super) fn context_help(&self) -> Vec<String> {
        let mut lines = Vec::new();
        match &self.data {
            WorkResult::Workflow {
                items,
                partial,
                deliveries,
            } => {
                lines.push(if *partial {
                    "Workflow page is partial · earlier history is not loaded".into()
                } else {
                    "Workflow page · newest retained requests".into()
                });
                if let Some(item) = items.get(self.cursor.selected().unwrap_or_default()) {
                    lines.push(format!(
                        "Observed owner · {} / {} · worker {} · turn {}",
                        item.owner.source,
                        item.owner.session,
                        item.owner.worker.as_deref().unwrap_or("session"),
                        item.owner.turn.as_deref().unwrap_or("unscoped"),
                    ));
                    lines.push(format!(
                        "Approval state · {} · Seen only acknowledges locally",
                        if item.seen { "seen" } else { "pending" }
                    ));
                }
                if let Some((_, delivery)) = deliveries.iter().find(|(request, _)| {
                    items
                        .get(self.cursor.selected().unwrap_or_default())
                        .is_some_and(|item| item == request)
                }) {
                    lines.push(format!(
                        "Delivery · {} · attempt {} · policy revision {}",
                        delivery_label(delivery.state),
                        delivery.attempt,
                        delivery.policy_revision
                    ));
                }
                lines.push(
                    "Settings dirty drafts require a second Esc to discard · Ctrl+S saves".into(),
                );
            }
            WorkResult::Tasks { .. } => {
                lines.push(
                    "Saved task search is page-local · the loaded count is not whole-history coverage"
                        .into(),
                );
                if self.task_search.active() {
                    lines.push(format!(
                        "Task filter · {} · Esc clears, Ctrl+A clears the draft",
                        self.task_search.query()
                    ));
                }
                lines.push("Brief and decisions carry the task revision they were read at".into());
            }
            WorkResult::Handoffs { .. } => {
                lines.push(
                    "Handoff preview is operator-authored · export writes Markdown and HTML to a new directory"
                        .into(),
                );
            }
            _ => {}
        }
        lines
    }

    pub(super) fn workflow_visible(&self) -> bool {
        matches!(self.data, WorkResult::Workflow { .. })
    }

    pub(super) fn tasks_visible(&self) -> bool {
        matches!(
            self.data,
            WorkResult::Tasks { .. } | WorkResult::TaskPage { .. }
        )
    }

    pub(super) fn handoffs_visible(&self) -> bool {
        matches!(self.data, WorkResult::Handoffs { .. })
    }

    pub(super) fn decisions_visible(&self) -> bool {
        self.task_decisions.is_some() && self.decision_draft.is_none()
    }

    /// Whether the task Decisions view has no selectable decision version.
    /// Independent of an open draft so adding the first version cannot
    /// re-advertise superseding.
    pub(super) fn decisions_without_version(&self) -> bool {
        self.task_decisions
            .as_ref()
            .is_some_and(|decisions| decisions.items.get(decisions.selected).is_none())
    }

    pub(super) fn handoff_preview_visible(&self) -> bool {
        self.handoff_preview.is_some() && self.handoff_export.is_none()
    }

    pub(super) fn prompt_owner(&self) -> Option<&WorkAnchor> {
        if matches!(self.data, WorkResult::Prompts(_)) && !self.help && !self.editing() {
            self.target.as_ref()
        } else {
            None
        }
    }

    pub(super) fn workflow_refresh(&self) -> Option<WorkCommand> {
        if matches!(self.data, WorkResult::Workflow { .. })
            && !self.help
            && self.resume_preview.is_none()
            && self.workflow_settings.is_none()
            && self.storage_settings.is_none()
        {
            Some(if self.show_workflow_alerts {
                WorkCommand::WorkflowAlerts
            } else {
                WorkCommand::Workflow
            })
        } else {
            None
        }
    }

    pub(super) fn accept_resume(
        &mut self,
        receipt: Box<WorkflowResume>,
    ) -> Result<String, &'static str> {
        let WorkResult::Workflow { items, .. } = &self.data else {
            return Err("The selected workflow request changed");
        };
        if self.help
            || self.cursor.selected().and_then(|index| items.get(index)) != Some(&receipt.request)
        {
            return Err("The selected workflow request changed");
        }
        let command = receipt
            .command()
            .ok_or("Native resume is unavailable for this request")?;
        self.resume_preview = Some((receipt, command.clone()));
        Ok(command)
    }

    pub(super) fn accept_delivery(
        &mut self,
        updated: &WorkflowDelivery,
    ) -> Result<&'static str, &'static str> {
        let applied = if self.show_workflow_alerts {
            self.workflow_alerts
                .as_mut()
                .is_some_and(|alerts| alerts.accept_delivery(updated))
        } else if let WorkResult::Workflow {
            items, deliveries, ..
        } = &mut self.data
        {
            deliveries.iter_mut().any(|(request, stored)| {
                request.proof.history_identity.as_deref()
                    == Some(updated.authority.history_identity.as_str())
                    && request.proof.snapshot_id == updated.authority.snapshot_id
                    && items.contains(request)
                    && replace_delivery_state(stored, updated)
            })
        } else {
            false
        };
        if applied {
            Ok(delivery_label(updated.state))
        } else {
            Err("The workflow delivery receipt changed")
        }
    }

    pub(super) fn can_open_request(&self) -> bool {
        if self.help
            || self.show_workflow_alerts
            || self.workflow_settings.is_some()
            || self.storage_settings.is_some()
            || self.resume_preview.is_some()
        {
            return false;
        }
        match &self.data {
            WorkResult::Workflow { items, .. } | WorkResult::AttentionRequests(items) => self
                .cursor
                .selected()
                .is_some_and(|index| index < items.len()),
            _ => false,
        }
    }

    pub(super) fn note_seen(&mut self, recorded: &RequestEntry) {
        if let WorkResult::Workflow { items, .. } | WorkResult::AttentionRequests(items) =
            &mut self.data
            && let Some(entry) = items.iter_mut().find(|entry| {
                entry.owner == recorded.owner
                    && entry.event_id == recorded.event_id
                    && entry.revision == recorded.revision
            })
        {
            entry.seen = true;
        }
    }

    fn reset_cursor(&mut self) {
        self.cursor = ListState::default().with_selected((self.len() != 0).then_some(0));
        self.review_note_scroll = 0;
    }

    fn len(&self) -> usize {
        match &self.data {
            WorkResult::Evaluations(page) => page.rows.len(),
            WorkResult::HostHistory(page) | WorkResult::HostInventory(page) => {
                self.host_level.len(page, &self.host_filter)
            }
            WorkResult::HostNow(capture) => capture.as_ref().map_or(0, |capture| {
                host::current_indices(&capture.sample, &self.host_filter).len()
            }),
            WorkResult::ReviewNotes { items, .. } => items.len(),
            WorkResult::Tasks { .. } => self.task_indices().len(),
            WorkResult::Handoffs { items, .. } => items.len(),
            WorkResult::TaskLinks { items, .. } => items.len(),
            WorkResult::TaskWorkspace { .. } => 0,
            WorkResult::Workflow { items, .. } | WorkResult::AttentionRequests(items) => {
                items.len()
            }
            WorkResult::Prompts(items) => items.len(),
            WorkResult::Conversation(_) => 0,
            WorkResult::TelemetrySpans(spans) => spans.len(),
            WorkResult::Investigation(_)
            | WorkResult::InvestigationTurns { .. }
            | WorkResult::ReviewDocument { .. }
            | WorkResult::ChangeDiff { .. }
            | WorkResult::ReviewExcerpts { .. }
            | WorkResult::TaskDraft { .. }
            | WorkResult::TaskBrief { .. }
            | WorkResult::TaskDecisions { .. }
            | WorkResult::TaskPage { .. }
            | WorkResult::HandoffPreview { .. }
            | WorkResult::WorkflowAlerts(_)
            | WorkResult::WorkflowSettings { .. }
            | WorkResult::StorageSettings { .. }
            | WorkResult::StorageCleanupPreview { .. }
            | WorkResult::StorageProfileChanged { .. }
            | WorkResult::WorkflowResume(_)
            | WorkResult::WorkflowDeliveryUpdated(_)
            | WorkResult::Seen(_)
            | WorkResult::PromptHistory(_)
            | WorkResult::RequestActions { .. }
            | WorkResult::RequestStatus { .. }
            | WorkResult::Status(_) => 0,
        }
    }

    fn selected_task(&self) -> Option<&TaskEntry> {
        self.task_at(self.cursor.selected().unwrap_or_default())
    }

    fn task_indices(&self) -> Vec<usize> {
        let WorkResult::Tasks { items, .. } = &self.data else {
            return Vec::new();
        };
        self.task_page_filtered(items)
    }

    fn task_at(&self, position: usize) -> Option<&TaskEntry> {
        let WorkResult::Tasks { items, .. } = &self.data else {
            return None;
        };
        self.task_indices()
            .get(position)
            .and_then(|index| items.get(*index))
    }

    fn task_project_for_anchor(&self, anchor: &WorkAnchor) -> Option<String> {
        let WorkResult::Tasks { items, .. } = &self.data else {
            return None;
        };
        items
            .iter()
            .filter(|task| {
                task.anchor.as_ref().is_some_and(|candidate| {
                    candidate.source == anchor.source
                        && candidate.session == anchor.session
                        && candidate.worker == anchor.worker
                })
            })
            .find_map(|task| {
                task.workspace_directory
                    .as_deref()
                    .and_then(task_project_basename)
            })
    }

    pub(super) fn start_task_search(&mut self) {
        if matches!(self.data, WorkResult::Tasks { .. }) {
            let _ = self.task_search.key(KeyCode::Char('/'));
        }
    }

    fn task_filter_key(&mut self, key: KeyCode) -> bool {
        if !matches!(self.data, WorkResult::Tasks { .. }) {
            return false;
        }
        if key != KeyCode::Char('/')
            && !self.task_search.editing()
            && !(key == KeyCode::Esc && self.task_search.active())
        {
            return false;
        }
        let previous = self.cursor.selected();
        let previous_id = self
            .task_at(previous.unwrap_or_default())
            .map(|task| task.id);
        match self.task_search.key(key) {
            crate::pane_filter::FilterKey::Ignored => false,
            crate::pane_filter::FilterKey::Handled => true,
            crate::pane_filter::FilterKey::Changed => {
                let visible = self.task_indices();
                let position = previous_id
                    .and_then(|id| {
                        visible.iter().position(|index| {
                            matches!(&self.data, WorkResult::Tasks { items, .. }
                                if items.get(*index).is_some_and(|task| task.id == id))
                        })
                    })
                    .unwrap_or_else(|| {
                        crate::pane_filter::selection(&visible, previous).unwrap_or_default()
                    });
                self.cursor
                    .select((!visible.is_empty()).then_some(position));
                self.review_note_scroll = 0;
                true
            }
        }
    }

    fn workflow_delivery(&self, index: usize) -> Option<&WorkflowDelivery> {
        let WorkResult::Workflow {
            items, deliveries, ..
        } = &self.data
        else {
            return None;
        };
        let selected = items.get(index)?;
        deliveries
            .iter()
            .find(|(request, delivery)| {
                request == selected
                    && selected.proof.history_identity.as_deref()
                        == Some(delivery.authority.history_identity.as_str())
                    && selected.proof.snapshot_id == delivery.authority.snapshot_id
            })
            .map(|(_, delivery)| delivery)
    }

    fn current_process_identity(
        &self,
    ) -> Option<(Option<agenturm_kernel::ExtensionId>, String, u32, u64)> {
        let WorkResult::HostNow(Some(capture)) = &self.data else {
            return None;
        };
        let visible = host::current_indices(&capture.sample, &self.host_filter);
        let index = *visible.get(self.cursor.selected()?)?;
        let process = &capture.sample.processes[index];
        Some((
            capture.recorded_source.clone(),
            capture.sample.boot_id.clone(),
            process.pid,
            process.start_ticks,
        ))
    }

    pub(super) fn host_filter_key(&mut self, key: KeyCode) -> bool {
        use crate::pane_filter::{self, FilterKey};

        if self.help || self.editing() || self.host_inspection.is_some() {
            return false;
        }
        match &self.data {
            WorkResult::HostHistory(page) | WorkResult::HostInventory(page) => self
                .host_level
                .filter_key(page, &mut self.host_filter, &mut self.cursor, key),
            WorkResult::HostNow(Some(capture)) => {
                let previous = self.cursor.selected().and_then(|row| {
                    host::current_indices(&capture.sample, &self.host_filter)
                        .get(row)
                        .copied()
                });
                match self.host_filter.key(key) {
                    FilterKey::Ignored => false,
                    FilterKey::Handled => true,
                    FilterKey::Changed => {
                        let visible = host::current_indices(&capture.sample, &self.host_filter);
                        self.cursor = ListState::default()
                            .with_selected(pane_filter::selection(&visible, previous));
                        true
                    }
                }
            }
            _ => false,
        }
    }

    pub(super) fn key(&mut self, key: event::KeyEvent) -> WorkInput {
        self.notice = None;
        if let Some(input) = self.overlay_key(key) {
            return input;
        }
        if self.resume_preview.is_some() {
            return match key.code {
                KeyCode::Esc => {
                    self.resume_preview = None;
                    WorkInput::Back
                }
                KeyCode::Char('c') => self
                    .resume_preview
                    .as_ref()
                    .map_or(WorkInput::None, |(_, command)| {
                        WorkInput::Copy(command.clone())
                    }),
                _ => WorkInput::None,
            };
        }
        if let Some(settings) = &mut self.storage_settings {
            let input = settings.key(key);
            if matches!(input, WorkInput::Back | WorkInput::Close) {
                self.storage_settings = None;
            }
            return input;
        }
        if let Some(settings) = &mut self.workflow_settings {
            let input = settings.key(key);
            if matches!(input, WorkInput::Back) {
                self.workflow_settings = None;
            }
            return input;
        }
        if key.code == KeyCode::F(1) || (self.help && key.code == KeyCode::Esc) {
            self.help = !self.help;
            return WorkInput::None;
        }
        if self.help {
            return WorkInput::None;
        }
        if self.draft.is_some() {
            let draft = self.draft.as_ref().expect("draft present");
            let authored = draft.authored();
            let initial = self.draft_initial.get_or_insert_with(|| authored.clone());
            if key.code == KeyCode::Esc && *initial != authored && !self.draft_discard {
                self.draft_discard = true;
                return WorkInput::None;
            }
            if key.code != KeyCode::Esc {
                self.draft_discard = false;
            }
            let input = self.edit_key(key);
            if self.draft.is_none() {
                self.draft_initial = None;
                self.draft_discard = false;
            }
            return input;
        }
        if self.task_filter_key(key.code) {
            return WorkInput::None;
        }
        if key.code == KeyCode::Char('?') {
            self.help = true;
            return WorkInput::None;
        }
        let selected = self.cursor.selected().unwrap_or_default();
        if matches!(self.data, WorkResult::Workflow { .. }) {
            if key.code == KeyCode::Char('S') {
                return WorkInput::Command(WorkCommand::WorkflowSettings);
            }
            if self.show_workflow_alerts
                && let Some(alerts) = &mut self.workflow_alerts
            {
                if alerts.inspecting() {
                    return alerts.key(key.code);
                }
                match key.code {
                    KeyCode::Esc | KeyCode::Tab => {
                        self.show_workflow_alerts = false;
                        return WorkInput::Back;
                    }
                    KeyCode::Char('R') => return WorkInput::Command(WorkCommand::WorkflowAlerts),
                    KeyCode::Char('T') => {
                        return alerts.retry().map_or(WorkInput::None, WorkInput::Command);
                    }
                    _ => return alerts.key(key.code),
                }
            }
            if key.code == KeyCode::Tab {
                return WorkInput::Command(WorkCommand::WorkflowAlerts);
            }
            if key.code == KeyCode::Char('T') {
                return self
                    .workflow_delivery(selected)
                    .and_then(retry_command)
                    .map_or(WorkInput::None, WorkInput::Command);
            }
        }
        if let WorkResult::HostNow(capture) = &self.data {
            if let Some(inspection) = &mut self.host_inspection {
                if key.code == KeyCode::Esc {
                    self.host_inspection = None;
                } else {
                    let (page, limit) = self.host_inspection_bounds;
                    inspection.key(key.code, page, limit);
                }
                return WorkInput::None;
            }
            match key.code {
                KeyCode::Esc => return WorkInput::Close,
                KeyCode::Char('R') => return WorkInput::Command(WorkCommand::HostNow),
                KeyCode::Enter if capture.is_some() => {
                    self.host_inspection =
                        host::current_present(capture.as_deref(), &self.host_filter)
                            .table
                            .open_inspection(selected);
                    return WorkInput::None;
                }
                _ => {}
            }
        }
        if let WorkResult::HostHistory(page) | WorkResult::HostInventory(page) = &self.data
            && !matches!(
                key.code,
                KeyCode::Down | KeyCode::Up | KeyCode::Char('j' | 'k')
            )
        {
            return self.host_level.action(
                page,
                &mut self.cursor,
                &self.host_filter,
                key.code,
                matches!(self.data, WorkResult::HostInventory(_)),
            );
        }
        match key.code {
            KeyCode::Esc if self.evaluation_return.is_some() => {
                let saved = self
                    .evaluation_return
                    .take()
                    .expect("evaluation return checked");
                self.data = WorkResult::Evaluations(saved.page);
                self.cursor = saved.cursor;
                self.review_note_scroll = saved.scroll;
                WorkInput::Back
            }
            KeyCode::Esc => WorkInput::Close,
            KeyCode::PageDown if self.scrollable_details() => {
                self.review_note_scroll = self.review_note_scroll.saturating_add(4);
                WorkInput::None
            }
            KeyCode::PageUp if self.scrollable_details() => {
                self.review_note_scroll = self.review_note_scroll.saturating_sub(4);
                WorkInput::None
            }
            KeyCode::Down | KeyCode::Char('j') if self.len() != 0 => {
                self.cursor.select(Some((selected + 1).min(self.len() - 1)));
                self.review_note_scroll = 0;
                WorkInput::None
            }
            KeyCode::Up | KeyCode::Char('k') if self.len() != 0 => {
                self.cursor.select(Some(selected.saturating_sub(1)));
                self.review_note_scroll = 0;
                WorkInput::None
            }
            _ => self.action(key.code, selected),
        }
    }

    /// Review, brief, decision and handoff overlays own their keys before the
    /// list beneath them. A dirty brief or decision requires an explicit second
    /// Escape; the shell never discards an authored draft silently.
    fn overlay_key(&mut self, key: event::KeyEvent) -> Option<WorkInput> {
        if let Some((_, text, _)) = &self.review_document {
            return match key.code {
                KeyCode::Esc => {
                    self.review_document = None;
                    Some(WorkInput::None)
                }
                KeyCode::Char('c') => {
                    let text = if let Some(composer) = &self.review_composer {
                        let (_, included) = composer.exportable();
                        let mut copy = text.clone();
                        for excerpt in included {
                            copy.push_str(&format!(
                                "\n{} · {} · {}",
                                excerpt.kind, excerpt.label, excerpt.source
                            ));
                        }
                        copy
                    } else {
                        text.clone()
                    };
                    Some(WorkInput::Copy(text))
                }
                KeyCode::Down | KeyCode::Char('j') | KeyCode::PageDown => {
                    self.review_note_scroll = self.review_note_scroll.saturating_add(4);
                    Some(WorkInput::None)
                }
                KeyCode::Up | KeyCode::Char('k') | KeyCode::PageUp => {
                    self.review_note_scroll = self.review_note_scroll.saturating_sub(4);
                    Some(WorkInput::None)
                }
                _ => Some(WorkInput::None),
            };
        }
        if let Some((anchor, items, mut selection)) = self.review_excerpts.take() {
            let mut close = false;
            let mut input = WorkInput::None;
            match key.code {
                KeyCode::Esc => {
                    if let Some(composer) = &mut self.review_composer {
                        composer.cancel();
                    }
                    close = true;
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    let next = (selection.selected().unwrap_or_default() + 1)
                        .min(items.len().saturating_sub(1));
                    selection.select((!items.is_empty()).then_some(next));
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    let next = selection.selected().unwrap_or_default().saturating_sub(1);
                    selection.select((!items.is_empty()).then_some(next));
                }
                KeyCode::Char(' ') => {
                    if let Some(index) = selection.selected()
                        && let Some(item) = items.get(index)
                    {
                        let id = format!("{index}:{}", item.source);
                        if let Some(composer) = &mut self.review_composer {
                            composer.toggle_excerpt(&id);
                        }
                    }
                }
                KeyCode::Char('a') => {
                    if let Some(composer) = &mut self.review_composer {
                        let acknowledged = composer.redaction_acknowledged();
                        composer.acknowledge_redaction(!acknowledged);
                    }
                }
                KeyCode::Enter => {
                    let included = self
                        .review_composer
                        .as_ref()
                        .map(|composer| {
                            composer
                                .included_excerpts()
                                .into_iter()
                                .cloned()
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    if let Some(first) = included.first() {
                        let note = included
                            .iter()
                            .map(|excerpt| format!("{} · {}", excerpt.kind, excerpt.label))
                            .collect::<Vec<_>>()
                            .join("\n");
                        input = WorkInput::Command(WorkCommand::DraftReviewTask {
                            anchor: anchor.clone(),
                            title: format!("Excerpt · {}", first.label),
                            note,
                        });
                        close = true;
                    }
                }
                _ => {}
            }
            if !close {
                self.review_excerpts = Some((anchor, items, selection));
            }
            return Some(input);
        }
        if let Some(form) = &mut self.handoff_export {
            match key.code {
                KeyCode::Esc => {
                    self.handoff_export = None;
                    return Some(WorkInput::None);
                }
                KeyCode::Enter => {
                    if let Err(message) = validate_export_directory(&form.directory) {
                        form.message = Some(message);
                        return Some(WorkInput::None);
                    }
                    form.message = None;
                    return Some(WorkInput::Command(WorkCommand::ExportHandoffAs {
                        id: form.id,
                        directory: form.directory.trim().to_owned(),
                    }));
                }
                KeyCode::Backspace => {
                    form.directory.pop();
                    form.message = None;
                }
                KeyCode::Char(c)
                    if !c.is_control()
                        && !key.modifiers.contains(KeyModifiers::CONTROL)
                        && form.directory.len() + c.len_utf8() <= 4096 =>
                {
                    form.directory.push(c);
                    form.message = None;
                }
                _ => {}
            }
            return Some(WorkInput::None);
        }
        if let Some(preview) = &self.handoff_preview {
            return match key.code {
                KeyCode::Esc => {
                    self.handoff_preview = None;
                    Some(WorkInput::None)
                }
                KeyCode::Char('c') => Some(WorkInput::Copy(preview.text.clone())),
                KeyCode::Char('x') => {
                    self.handoff_export = Some(HandoffExportForm {
                        id: preview.id,
                        format: preview.format.clone(),
                        directory: String::new(),
                        from: preview.from.clone(),
                        from_project: preview.from_project.clone(),
                        to: preview.to.clone(),
                        to_project: preview.to_project.clone(),
                        message: None,
                    });
                    Some(WorkInput::None)
                }
                KeyCode::Char('f') | KeyCode::Tab => {
                    let next = if preview.format == "html" {
                        "markdown"
                    } else {
                        "html"
                    };
                    Some(WorkInput::Command(WorkCommand::PreviewHandoff {
                        id: preview.id,
                        format: next.into(),
                    }))
                }
                KeyCode::Down | KeyCode::Char('j') | KeyCode::PageDown => {
                    self.review_note_scroll = self.review_note_scroll.saturating_add(4);
                    Some(WorkInput::None)
                }
                KeyCode::Up | KeyCode::Char('k') | KeyCode::PageUp => {
                    self.review_note_scroll = self.review_note_scroll.saturating_sub(4);
                    Some(WorkInput::None)
                }
                _ => Some(WorkInput::None),
            };
        }
        if let Some(brief) = &mut self.task_brief {
            let dirty = brief.fields != brief.initial;
            match key.code {
                KeyCode::Esc => {
                    if dirty && !brief.dirty_confirm {
                        brief.dirty_confirm = true;
                    } else {
                        self.task_brief = None;
                    }
                }
                KeyCode::Tab => {
                    brief.active = (brief.active + 1) % BRIEF_LABELS.len();
                    brief.dirty_confirm = false;
                }
                KeyCode::BackTab => {
                    brief.active = (brief.active + BRIEF_LABELS.len() - 1) % BRIEF_LABELS.len();
                    brief.dirty_confirm = false;
                }
                KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    let fields = brief.fields.clone();
                    return Some(WorkInput::Command(WorkCommand::SaveTaskBrief {
                        id: brief.id,
                        expected_revision: brief.revision,
                        intent: fields[0].clone(),
                        acceptance_criteria: fields[1].clone(),
                        constraints: fields[2].clone(),
                        open_questions: fields[3].clone(),
                        next_action: fields[4].clone(),
                    }));
                }
                KeyCode::Backspace => {
                    brief.fields[brief.active].pop();
                    brief.dirty_confirm = false;
                }
                KeyCode::Enter => {
                    if brief.fields[brief.active].len() < 4096 {
                        brief.fields[brief.active].push('\n');
                        brief.dirty_confirm = false;
                    }
                }
                KeyCode::Char(c)
                    if !c.is_control()
                        && !key.modifiers.contains(KeyModifiers::CONTROL)
                        && brief.fields[brief.active].len() + c.len_utf8() <= 4096 =>
                {
                    brief.fields[brief.active].push(c);
                    brief.dirty_confirm = false;
                }
                _ => {}
            }
            return Some(WorkInput::None);
        }
        if let Some(draft) = &mut self.decision_draft {
            let dirty = [
                draft.text.clone(),
                draft.rationale.clone(),
                draft.scope.clone(),
            ] != draft.initial
                || draft.kind != draft.initial_kind;
            if key.code != KeyCode::Esc {
                draft.dirty_confirm = false;
            }
            match key.code {
                KeyCode::Esc => {
                    if dirty && !draft.dirty_confirm {
                        draft.dirty_confirm = true;
                    } else {
                        self.decision_draft = None;
                    }
                    return Some(WorkInput::None);
                }
                KeyCode::Tab => {
                    draft.field = (draft.field + 1) % 3;
                    return Some(WorkInput::None);
                }
                KeyCode::BackTab => {
                    draft.field = (draft.field + 2) % 3;
                    return Some(WorkInput::None);
                }
                KeyCode::Char('k') if key.modifiers == KeyModifiers::CONTROL => {
                    draft.kind = if draft.kind == "accepted" {
                        "rejected"
                    } else {
                        "accepted"
                    }
                    .into();
                }
                KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if draft.text.trim().is_empty() {
                        self.notice = Some("Decision text required");
                        return Some(WorkInput::None);
                    }
                    return Some(WorkInput::Command(WorkCommand::AddTaskDecision {
                        id: draft.id,
                        expected_revision: draft.revision,
                        kind: draft.kind.clone(),
                        text: draft.text.clone(),
                        rationale: draft.rationale.clone(),
                        scope: draft.scope.clone(),
                        supersedes_id: draft.supersedes,
                    }));
                }
                KeyCode::Backspace => {
                    match draft.field {
                        0 => draft.text.pop(),
                        1 => draft.rationale.pop(),
                        _ => draft.scope.pop(),
                    };
                }
                KeyCode::Char(c)
                    if !c.is_control() && !key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    match draft.field {
                        0 => draft.text.push(c),
                        1 => draft.rationale.push(c),
                        _ => draft.scope.push(c),
                    }
                }
                _ => {}
            }
            return Some(WorkInput::None);
        }
        if let Some(decisions) = &mut self.task_decisions {
            match key.code {
                KeyCode::Esc => {
                    if self.decision_draft.is_some() {
                        self.decision_draft = None;
                    } else {
                        self.task_decisions = None;
                    }
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    decisions.selected =
                        (decisions.selected + 1).min(decisions.items.len().saturating_sub(1));
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    decisions.selected = decisions.selected.saturating_sub(1);
                }
                KeyCode::Char('n') => {
                    self.decision_draft = Some(DecisionDraft {
                        id: decisions.id,
                        revision: decisions.revision,
                        supersedes: None,
                        kind: "accepted".into(),
                        field: 0,
                        text: String::new(),
                        rationale: String::new(),
                        scope: String::new(),
                        initial: Default::default(),
                        initial_kind: "accepted".into(),
                        dirty_confirm: false,
                    });
                }
                KeyCode::Char('s') => {
                    if let Some(item) = decisions.items.get(decisions.selected) {
                        self.decision_draft = Some(DecisionDraft {
                            id: decisions.id,
                            revision: decisions.revision,
                            supersedes: Some(item.id),
                            kind: item.kind.clone(),
                            field: 0,
                            text: item.text.clone(),
                            rationale: item.rationale.clone(),
                            scope: item.scope.clone(),
                            initial: [
                                item.text.clone(),
                                item.rationale.clone(),
                                item.scope.clone(),
                            ],
                            initial_kind: item.kind.clone(),
                            dirty_confirm: false,
                        });
                    }
                }
                _ => {}
            }
            if self.decision_draft.is_some() {
                // The new draft owns the next keys.
                return Some(WorkInput::None);
            }
            return Some(WorkInput::None);
        }
        None
    }

    fn action(&mut self, key: KeyCode, selected: usize) -> WorkInput {
        match (&self.data, key) {
            (WorkResult::Evaluations(page), key) => return page.action(key, selected),
            (WorkResult::ReviewNotes { session, .. }, KeyCode::Char('e')) => {
                self.draft = Some(Draft::ReviewNote {
                    session: session.clone(),
                    note: String::new(),
                });
            }
            (WorkResult::Tasks { .. }, KeyCode::Char('n' | 'N')) => {
                self.draft = Some(Draft::Task {
                    id: None,
                    revision: None,
                    anchor: (key == KeyCode::Char('n'))
                        .then(|| self.target.clone())
                        .flatten(),
                    title: String::new(),
                    note: String::new(),
                    editing_note: false,
                });
            }
            (WorkResult::Tasks { .. }, KeyCode::Char('e'))
                if let Some(task) = self.task_at(selected) =>
            {
                self.draft = Some(Draft::Task {
                    id: Some(task.id),
                    revision: Some(task.revision),
                    anchor: task.anchor.clone(),
                    title: task.title.clone(),
                    note: task.note.clone(),
                    editing_note: false,
                });
            }
            (WorkResult::Tasks { .. }, KeyCode::Char('c'))
                if let Some(task) = self.task_at(selected) =>
            {
                return WorkInput::Command(WorkCommand::CompleteTask {
                    id: task.id,
                    revision: task.revision,
                    completed: !task.completed,
                });
            }
            (WorkResult::Tasks { .. }, KeyCode::Char('h'))
                if let Some(task) = self.task_at(selected)
                    && let Some(from) = task.anchor.clone()
                    && let Some(to) = self.target.clone()
                    && (from.source != to.source || from.session != to.session) =>
            {
                let from_project = task
                    .workspace_directory
                    .as_deref()
                    .and_then(task_project_basename);
                let to_project = self.task_project_for_anchor(&to);
                self.draft = Some(Draft::Handoff {
                    id: None,
                    from,
                    to,
                    from_project,
                    to_project,
                    note: String::new(),
                });
            }
            (WorkResult::Tasks { .. }, KeyCode::Char('l'))
                if let Some(item) = self.task_at(selected)
                    && let Some(anchor) = self.target.clone() =>
            {
                return WorkInput::Command(WorkCommand::LinkTask {
                    id: item.id,
                    anchor,
                });
            }
            (WorkResult::Tasks { .. }, KeyCode::Char('r'))
                if let Some(item) = self.task_at(selected) =>
            {
                return WorkInput::Command(WorkCommand::TaskLinks(item.id));
            }
            (WorkResult::Tasks { .. }, KeyCode::Char('p'))
                if let Some(item) = self.task_at(selected) =>
            {
                return WorkInput::Command(WorkCommand::TaskBrief(item.id));
            }
            (WorkResult::Tasks { .. }, KeyCode::Char('v'))
                if let Some(item) = self.task_at(selected) =>
            {
                return WorkInput::Command(WorkCommand::TaskDecisions(item.id));
            }
            (WorkResult::TaskLinks { id, items }, KeyCode::Delete)
                if let Some(anchor) = items.get(selected) =>
            {
                return WorkInput::Command(WorkCommand::UnlinkTask {
                    id: *id,
                    anchor: anchor.clone(),
                });
            }
            (WorkResult::Tasks { .. }, KeyCode::Char('g'))
                if let Some(item) = self.task_at(selected) =>
            {
                return WorkInput::Command(WorkCommand::TaskWorkspace(item.id));
            }
            (WorkResult::Tasks { .. }, KeyCode::Char('G'))
                if let Some(item) = self.task_at(selected) =>
            {
                self.draft = Some(Draft::Capture {
                    id: item.id,
                    directory: String::new(),
                });
            }
            (WorkResult::Tasks { .. }, KeyCode::Char('o')) => {
                return WorkInput::Command(WorkCommand::Handoffs(None));
            }
            (
                WorkResult::TaskLinks { .. } | WorkResult::TaskWorkspace { .. },
                KeyCode::Char('b'),
            ) => {
                return WorkInput::Command(WorkCommand::Tasks(None));
            }
            (WorkResult::Tasks { .. }, KeyCode::Delete)
                if let Some(item) = self.task_at(selected) =>
            {
                self.draft = Some(Draft::Delete {
                    id: item.id,
                    handoff: false,
                    label: crate::human_task_title(&item.title).to_owned(),
                });
            }
            (WorkResult::Handoffs { items, .. }, KeyCode::Delete)
                if let Some(item) = items.get(selected) =>
            {
                self.draft = Some(Draft::Delete {
                    id: item.id,
                    handoff: true,
                    label: format!(
                        "{} → {}",
                        item.from_project.as_deref().unwrap_or("source session"),
                        item.to_project.as_deref().unwrap_or("destination session")
                    ),
                });
            }
            (WorkResult::Handoffs { items, .. }, KeyCode::Char('e'))
                if let Some(item) = items.get(selected) =>
            {
                self.draft = Some(Draft::Handoff {
                    id: Some(item.id),
                    from: item.from.clone(),
                    to: item.to.clone(),
                    from_project: item.from_project.clone(),
                    to_project: item.to_project.clone(),
                    note: item.note.clone(),
                });
            }
            (WorkResult::Handoffs { items, .. }, KeyCode::Char('x'))
                if let Some(item) = items.get(selected) =>
            {
                return WorkInput::Command(WorkCommand::PreviewHandoff {
                    id: item.id,
                    format: "markdown".into(),
                });
            }
            (WorkResult::Handoffs { .. }, KeyCode::Char('b')) => {
                return WorkInput::Command(WorkCommand::Tasks(None));
            }
            (
                WorkResult::Tasks {
                    older: Some(before),
                    ..
                },
                crate::keymap::OLDER,
            ) => return WorkInput::Command(WorkCommand::Tasks(Some(*before))),
            (
                WorkResult::Handoffs {
                    older: Some(before),
                    ..
                },
                crate::keymap::OLDER,
            ) => return WorkInput::Command(WorkCommand::Handoffs(Some(*before))),
            (WorkResult::Tasks { .. }, crate::keymap::NEWER | crate::keymap::LATEST) => {
                return WorkInput::Command(WorkCommand::Tasks(None));
            }
            (WorkResult::Handoffs { .. }, crate::keymap::NEWER | crate::keymap::LATEST) => {
                return WorkInput::Command(WorkCommand::Handoffs(None));
            }
            (
                WorkResult::Workflow { items, .. } | WorkResult::AttentionRequests(items),
                KeyCode::Enter,
            ) if let Some(item) = items.get(selected) => {
                return WorkInput::OpenRequest(Box::new(item.clone()));
            }
            (WorkResult::AttentionRequests(items), KeyCode::Char('r' | 'X'))
                if let Some(item) = items.get(selected).filter(|item| !item.seen) =>
            {
                return WorkInput::Command(WorkCommand::Seen(item.clone()));
            }
            (WorkResult::Workflow { .. }, KeyCode::Char('R')) => {
                return WorkInput::Command(WorkCommand::Workflow);
            }
            (WorkResult::Workflow { items, .. }, KeyCode::Char('r' | 's' | 'X'))
                if let Some(item) = items.get(selected) =>
            {
                return WorkInput::Command(WorkCommand::Seen(item.clone()));
            }
            (WorkResult::Workflow { items, .. }, KeyCode::Char('l'))
                if let Some(item) = items.get(selected) =>
            {
                return WorkInput::Command(WorkCommand::Locate(item.clone()));
            }
            (WorkResult::Workflow { items, .. }, KeyCode::Char('c'))
                if let Some(item) = items.get(selected) =>
            {
                return WorkInput::Command(WorkCommand::WorkflowResume(item.clone()));
            }
            (WorkResult::Prompts(items), KeyCode::Enter)
                if let Some(item) = items.get(selected) =>
            {
                return WorkInput::Reveal(item.clone());
            }
            (WorkResult::TelemetrySpans(spans), KeyCode::Enter)
                if let Some(span) = spans.get(selected) =>
            {
                return WorkInput::RevealTelemetry(span.clone());
            }
            _ => {}
        }
        WorkInput::None
    }

    fn edit_key(&mut self, key: event::KeyEvent) -> WorkInput {
        if key.code == KeyCode::Esc {
            self.draft = None;
            return WorkInput::None;
        }
        let draft = self.draft.as_mut().expect("draft is active");
        if let Draft::Delete { id, handoff, .. } = draft {
            return if key.code == KeyCode::Char('y') {
                WorkInput::Command(if *handoff {
                    WorkCommand::DeleteHandoff(*id)
                } else {
                    WorkCommand::DeleteTask(*id)
                })
            } else {
                WorkInput::None
            };
        }
        if key.code == KeyCode::Char('s') && key.modifiers.contains(KeyModifiers::CONTROL) {
            let (input, notice) = match draft {
                Draft::ReviewNote { session, note } => {
                    if note.trim().is_empty() {
                        (WorkInput::None, Some("Review note required"))
                    } else {
                        (
                            WorkInput::Command(WorkCommand::SaveReviewNote {
                                session: session.clone(),
                                note: note.clone(),
                            }),
                            None,
                        )
                    }
                }
                Draft::Task {
                    id,
                    revision,
                    anchor,
                    title,
                    note,
                    ..
                } => {
                    if title.trim().is_empty() {
                        (WorkInput::None, Some("Task title required"))
                    } else {
                        (
                            WorkInput::Command(WorkCommand::SaveTask {
                                id: *id,
                                revision: *revision,
                                anchor: anchor.clone(),
                                title: title.trim().to_owned(),
                                note: note.clone(),
                            }),
                            None,
                        )
                    }
                }
                Draft::Handoff {
                    id, from, to, note, ..
                } => {
                    if note.trim().is_empty() {
                        (WorkInput::None, Some("Handoff note required"))
                    } else {
                        (
                            WorkInput::Command(WorkCommand::SaveHandoff {
                                id: *id,
                                from: from.clone(),
                                to: to.clone(),
                                note: note.clone(),
                            }),
                            None,
                        )
                    }
                }
                Draft::Capture { id, directory } => {
                    if directory.trim().is_empty() {
                        (WorkInput::None, Some("Directory required"))
                    } else {
                        (
                            WorkInput::Command(WorkCommand::CaptureWorkspace {
                                id: *id,
                                directory: directory.trim().into(),
                            }),
                            None,
                        )
                    }
                }
                Draft::Delete { .. } => (WorkInput::None, None),
            };
            if let Some(message) = notice {
                self.notice = Some(message);
            }
            return input;
        }
        let (value, limit) = match draft {
            Draft::ReviewNote { note, .. } => (note, 4096),
            Draft::Task {
                title,
                note,
                editing_note,
                ..
            } => {
                if key.code == KeyCode::Tab {
                    *editing_note = !*editing_note;
                    return WorkInput::None;
                }
                if *editing_note {
                    (note, 4096)
                } else {
                    (title, 120)
                }
            }
            Draft::Handoff { note, .. } => (note, 4096),
            Draft::Capture { directory, .. } => (directory, 1024),
            Draft::Delete { .. } => return WorkInput::None,
        };
        match key.code {
            KeyCode::Backspace => {
                value.pop();
            }
            KeyCode::Enter if limit == 4096 && value.len() < limit => value.push('\n'),
            KeyCode::Char(c)
                if !c.is_control()
                    && !key.modifiers.contains(KeyModifiers::CONTROL)
                    && value.len() + c.len_utf8() <= limit =>
            {
                value.push(c)
            }
            _ => {}
        }
        WorkInput::None
    }

    pub(super) fn editing(&self) -> bool {
        self.draft.is_some()
            || self.storage_settings.is_some()
            || self.workflow_settings.is_some()
            || self.task_brief.is_some()
            || self.decision_draft.is_some()
            || self.handoff_export.is_some()
    }

    fn scrollable_details(&self) -> bool {
        self.review_document.is_some()
            || self.handoff_preview.is_some()
            || matches!(
                self.data,
                WorkResult::ReviewNotes { .. } | WorkResult::Evaluations(_)
            )
    }

    pub(super) fn finish_export(&mut self) {
        self.handoff_export = None;
        self.handoff_preview = None;
    }

    pub(super) fn is_host_view(&self) -> bool {
        matches!(
            self.data,
            WorkResult::HostHistory(_) | WorkResult::HostInventory(_) | WorkResult::HostNow(_)
        )
    }

    pub(super) fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        pending: bool,
        status: Option<&str>,
        labels: &command_center::CatalogLabels,
    ) {
        if area.height < MIN_HEIGHT || area.width < MIN_WIDTH {
            frame.render_widget(
                Paragraph::new("Terminal too small · widen the window"),
                area,
            );
            return;
        }
        let status = status.or(self.notice);
        if let Some(settings) = &mut self.storage_settings {
            settings.draw(frame, pending, status);
            return;
        }
        if let Some(settings) = &self.workflow_settings {
            settings.draw(frame, pending, status);
            return;
        }
        if self.show_workflow_alerts
            && !self.help
            && let Some(alerts) = &mut self.workflow_alerts
        {
            alerts.draw(frame, pending, status, labels);
            return;
        }
        if let Some((title, text, scope)) = &self.review_document {
            let [header, body, footer] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Min(1),
                Constraint::Length(2),
            ])
            .areas(area);
            frame.render_widget(
                Paragraph::new(format!(" Agenturm / {}", visible_text(title)))
                    .style(heading_style()),
                header,
            );
            let mut lines = vec![
                Line::from(visible_text(scope)),
                Line::from(""),
                Line::from(visible_text(text)),
            ];
            if let Some(composer) = &self.review_composer {
                let included = composer.included_excerpts().len();
                let total = composer.excerpts().len();
                lines.push(Line::from(""));
                lines.push(Line::from(format!(
                    "Selection  {included}/{total} excerpts explicitly included · scope above"
                )));
                for line in composer.preview_lines() {
                    lines.push(Line::from(visible_text(&line)));
                }
            }
            frame.render_widget(
                Paragraph::new(lines)
                    .scroll((self.review_note_scroll, 0))
                    .block(panel(" Bounded review receipt "))
                    .wrap(Wrap { trim: false }),
                body,
            );
            draw_footer(
                frame,
                footer,
                "↑↓/PgUp/PgDn read · c copy receipt · Esc review",
                pending,
                status,
            );
            return;
        }
        if let WorkResult::ChangeDiff { title, lines } = &self.data {
            let [header, body, footer] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Min(1),
                Constraint::Length(2),
            ])
            .areas(area);
            frame.render_widget(
                Paragraph::new(" Change diff").style(heading_style()),
                header,
            );
            frame.render_widget(
                Paragraph::new(
                    lines
                        .iter()
                        .map(|line| Line::from(visible_text(line)))
                        .collect::<Vec<_>>(),
                )
                .wrap(Wrap { trim: false })
                .block(panel(format!(" {} ", visible_text(title)))),
                body,
            );
            draw_footer(
                frame,
                footer,
                "↑↓/PgUp/PgDn read · Esc back",
                pending,
                status,
            );
            return;
        }
        if let Some((_, items, selection)) = &mut self.review_excerpts {
            let [header, body, footer] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Min(1),
                Constraint::Length(2),
            ])
            .areas(area);
            frame.render_widget(
                Paragraph::new(" Agenturm / Review excerpts").style(heading_style()),
                header,
            );
            let preview = self
                .review_composer
                .as_ref()
                .map(ReviewComposer::preview_lines)
                .unwrap_or_default();
            let preview_height = u16::try_from(preview.len().min(6)).unwrap_or(6);
            let [list_area, preview_area] =
                Layout::vertical([Constraint::Min(1), Constraint::Length(preview_height)])
                    .areas(body);
            let list = items.iter().enumerate().map(|(index, item)| {
                let marker = if self.review_composer.as_ref().is_some_and(|composer| {
                    composer.is_selected(&format!("{index}:{}", item.source))
                }) {
                    "[x] "
                } else {
                    "[ ] "
                };
                ListItem::new(visible_text(&format!(
                    "{marker}{} · {}",
                    item.kind, item.label
                )))
            });
            frame.render_stateful_widget(
                List::new(list)
                    .block(panel(" Excerpts from this loaded page "))
                    .highlight_symbol("› ")
                    .highlight_style(selection_style()),
                list_area,
                selection,
            );
            if !preview.is_empty() {
                let lines: Vec<Line<'static>> = preview
                    .into_iter()
                    .map(|line| Line::from(visible_text(&line)))
                    .collect();
                frame.render_widget(
                    Paragraph::new(lines).block(panel(" Inclusion preview ")),
                    preview_area,
                );
            }
            draw_footer(
                frame,
                footer,
                "↑↓ select · Space include · a acknowledge · Enter draft task · Esc cancel",
                pending,
                status,
            );
            return;
        }
        if let Some(preview) = &self.handoff_preview
            && self.handoff_export.is_none()
        {
            let [header, body, footer] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Min(1),
                Constraint::Length(2),
            ])
            .areas(area);
            frame.render_widget(
                Paragraph::new(" Agenturm / Handoff preview").style(heading_style()),
                header,
            );
            let mut lines = vec![
                Line::from(format!(
                    "From  {}",
                    owner_label_with_project(
                        &preview.from,
                        labels,
                        preview.from_project.as_deref()
                    )
                )),
                Line::from(format!(
                    "To    {}",
                    owner_label_with_project(&preview.to, labels, preview.to_project.as_deref())
                )),
                Line::from(""),
            ];
            lines.extend(
                preview
                    .text
                    .lines()
                    .map(|line| Line::from(visible_text(line))),
            );
            frame.render_widget(
                Paragraph::new(lines)
                    .scroll((self.review_note_scroll, 0))
                    .wrap(Wrap { trim: false })
                    .block(panel(format!(" {} handoff preview ", preview.format))),
                body,
            );
            draw_footer(
                frame,
                footer,
                "↑↓/PgUp/PgDn read · c copy · Tab format · x export · Esc",
                pending,
                status,
            );
            return;
        }
        if let Some(form) = &self.handoff_export {
            let [header, body, footer] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Min(1),
                Constraint::Length(2),
            ])
            .areas(area);
            frame.render_widget(
                Paragraph::new(" Agenturm / Export handoff").style(heading_style()),
                header,
            );
            frame.render_widget(
                Paragraph::new(vec![
                    Line::from(format!(
                        "Saved handoff #{} · {} preview",
                        form.id, form.format
                    )),
                    Line::from(format!(
                        "From  {}",
                        owner_label_with_project(
                            &form.from,
                            labels,
                            form.from_project.as_deref()
                        )
                    )),
                    Line::from(format!(
                        "To    {}",
                        owner_label_with_project(&form.to, labels, form.to_project.as_deref())
                    )),
                    Line::from(""),
                    crate::components::field(
                        "New directory:",
                        &form.directory,
                        "destination path",
                        true,
                        body.width.saturating_sub(2),
                    ),
                    Line::from(""),
                    Line::from("Writes handoff.md and handoff.html to a new directory."),
                    Line::from(
                        "Existing destination is refused; private prompts and transcripts are not included.",
                    ),
                ])
                .block(panel(" Export "))
                .wrap(Wrap { trim: false }),
                body,
            );
            draw_footer(
                frame,
                footer,
                "Type a new directory · Enter export · Esc back",
                pending,
                form.message.or(status),
            );
            return;
        }
        if let Some(brief) = &self.task_brief {
            let [header, body, footer] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Min(1),
                Constraint::Length(2),
            ])
            .areas(area);
            frame.render_widget(
                Paragraph::new(" Agenturm / Task brief").style(heading_style()),
                header,
            );
            let mut lines = Vec::new();
            for (index, label) in BRIEF_LABELS.iter().enumerate() {
                let active = index == brief.active;
                lines.push(Line::styled(
                    format!("{} {label}", if active { "›" } else { " " }),
                    if active {
                        selection_style()
                    } else {
                        heading_style()
                    },
                ));
                for chunk in brief.fields[index].lines() {
                    lines.push(Line::from(visible_text(chunk)));
                }
                lines.push(Line::from(""));
            }
            let dirty = brief.fields != brief.initial;
            frame.render_widget(
                Paragraph::new(lines)
                    .block(panel(if dirty {
                        " Operator-authored brief fields · unsaved "
                    } else {
                        " Operator-authored brief fields "
                    }))
                    .wrap(Wrap { trim: false }),
                body,
            );
            let keys = if brief.dirty_confirm {
                "Esc again to discard · Ctrl+S save"
            } else {
                "Tab fields · Enter new line · Ctrl+S save · Esc cancel"
            };
            draw_footer(frame, footer, keys, pending, status);
            return;
        }
        if let Some(draft) = &self.decision_draft {
            let [header, body, footer] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Min(1),
                Constraint::Length(2),
            ])
            .areas(area);
            frame.render_widget(
                Paragraph::new(" Agenturm / Task decision").style(heading_style()),
                header,
            );
            let field = |index: usize, label: &str, value: &str| {
                let active = draft.field == index;
                vec![
                    Line::styled(
                        format!("{} {label}", if active { "›" } else { " " }),
                        if active {
                            selection_style()
                        } else {
                            heading_style()
                        },
                    ),
                    Line::from(visible_text(value)),
                    Line::from(""),
                ]
            };
            let mut lines = vec![
                Line::from(format!(
                    "{} · {}",
                    draft.kind,
                    draft
                        .supersedes
                        .map_or_else(|| "new version".into(), |id| format!("supersedes {id}"))
                )),
                Line::from(""),
            ];
            lines.extend(field(0, "Decision text", &draft.text));
            lines.extend(field(1, "Rationale", &draft.rationale));
            lines.extend(field(2, "Scope", &draft.scope));
            let dirty = draft.text != draft.initial[0]
                || draft.rationale != draft.initial[1]
                || draft.scope != draft.initial[2]
                || draft.kind != draft.initial_kind;
            frame.render_widget(
                Paragraph::new(lines)
                    .block(panel(if dirty {
                        " Accepted or rejected · versioned · unsaved "
                    } else {
                        " Accepted or rejected · versioned "
                    }))
                    .wrap(Wrap { trim: false }),
                body,
            );
            draw_footer(
                frame,
                footer,
                if draft.dirty_confirm {
                    "Esc again to discard · Ctrl+S save"
                } else {
                    "Tab fields · Ctrl+K kind · Ctrl+S save · Esc cancel"
                },
                pending,
                status,
            );
            return;
        }
        if let Some(decisions) = &self.task_decisions {
            let [header, body, footer] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Min(1),
                Constraint::Length(2),
            ])
            .areas(area);
            frame.render_widget(
                Paragraph::new(" Agenturm / Task decisions").style(heading_style()),
                header,
            );
            if decisions.items.is_empty() {
                frame.render_widget(
                    Paragraph::new("No decisions recorded").block(panel(" Versions ")),
                    body,
                );
                let hints = crate::components::legend("n Add · Esc Back", footer);
                let notice = status
                    .or(pending.then_some("Loading…"))
                    .map_or_else(Line::default, |message| {
                        Line::styled(visible_text(message), theme::muted())
                    });
                frame.render_widget(
                    Paragraph::new(vec![hints, notice]).style(theme::footer()),
                    footer,
                );
                return;
            }
            let items = decisions.items.iter().enumerate().map(|(index, item)| {
                let marker = if index == decisions.selected {
                    "›"
                } else {
                    " "
                };
                ListItem::new(visible_text(&format!(
                    "{marker} #{} {} · {}{}",
                    item.id,
                    item.kind,
                    item.text.lines().next().unwrap_or_default(),
                    item.supersedes
                        .map_or_else(String::new, |id| format!(" · supersedes {id}"))
                )))
            });
            frame.render_widget(List::new(items).block(panel(" Versions ")), body);
            draw_footer(
                frame,
                footer,
                "↑↓ versions · n add · s supersede · Esc task",
                pending,
                status,
            );
            return;
        }

        let footer_height = if matches!(
            self.data,
            WorkResult::Workflow { .. } | WorkResult::Tasks { .. } | WorkResult::Handoffs { .. }
        ) {
            3
        } else {
            2
        };
        let [header, body, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(footer_height),
        ])
        .areas(area);
        if let Some((receipt, command)) = &self.resume_preview {
            frame.render_widget(
                Paragraph::new(" Agenturm / Native resume command").style(heading_style()),
                header,
            );
            frame.render_widget(
                Paragraph::new(vec![
                    Line::from(format!(
                        "Owner  {}",
                        labels.request_context(&receipt.request.owner)
                    )),
                    Line::from(""),
                    Line::styled(command.clone(), label_style()),
                    Line::from(""),
                    Line::from("Copy with c · Agenturm never executes this command or approves the request."),
                    Line::from("Check for an active session before running the command."),
                ])
                .wrap(Wrap { trim: false })
                .block(panel(" Selected request ")),
                body,
            );
            draw_footer(
                frame,
                footer,
                "c copy command · Esc Workflow",
                pending,
                status,
            );
            return;
        }
        if self.help {
            frame.render_widget(Paragraph::new(" Workbench keys"), header);
            frame.render_widget(
                Paragraph::new("Tasks · n new linked · N blank · e edit · c done · / search page\nl link selected session or turn · r links · p brief · v decisions\nG capture Git · g saved Git · h new handoff · o handoffs\nHandoffs · e edit · x preview · c copy · export from the preview\nWorkflow · r seen · l locate · c copy resume · R refresh\nTab incidents · h older completions · S settings (dirty draft arms a discard) · T retry delivery\nIncident detail · observed owner · approval state · delivery attempt\nPrompts · Enter reveal · m activity details · Esc close\nHost history · Enter drill down · ] older · Esc back")
                    .wrap(Wrap { trim: false }).block(panel("")),
                body,
            );
            draw_footer(frame, footer, "F1 or Esc close help", pending, status);
            return;
        }
        if let Some(draft) = &self.draft {
            let (title, lines) = draft_text(draft, labels, body.width.saturating_sub(2));
            let dirty = self
                .draft_initial
                .as_ref()
                .is_some_and(|initial| initial != &draft.authored());
            let title = if dirty && !matches!(draft, Draft::Delete { .. }) {
                format!("{title} · unsaved")
            } else {
                title.to_owned()
            };
            let style = if matches!(draft, Draft::Delete { .. }) {
                theme::foreground(theme::palette().error).add_modifier(Modifier::BOLD)
            } else {
                heading_style()
            };
            frame.render_widget(Paragraph::new(title).style(style), header);
            let paragraph = if matches!(draft, Draft::ReviewNote { .. }) {
                let lines = wrap_review_note(lines, body);
                let scroll = note_scroll_limit(lines.len(), body);
                Paragraph::new(lines).scroll((scroll, 0))
            } else {
                Paragraph::new(lines).wrap(Wrap { trim: false })
            };
            frame.render_widget(paragraph.block(panel("")), body);
            let keys = if self.draft_discard {
                "Esc again to discard · Ctrl+S save"
            } else if matches!(draft, Draft::Delete { .. }) {
                "y delete · Esc cancel"
            } else if matches!(draft, Draft::ReviewNote { .. }) {
                "Enter new line · Ctrl+S save · Esc cancel"
            } else if matches!(draft, Draft::Task { .. }) {
                "Tab title/notes · Ctrl+S save · Esc cancel"
            } else {
                "Ctrl+S save · Esc cancel"
            };
            draw_footer(frame, footer, keys, pending, status);
            return;
        }
        if let WorkResult::TaskWorkspace {
            root,
            head,
            summary,
        } = &self.data
        {
            frame.render_widget(Paragraph::new(" Agenturm / Saved Git workspace"), header);
            let mut lines = vec![
                Line::from(visible_text(root)),
                Line::from(format!("HEAD  {}", visible_text(head))),
            ];
            lines.extend(summary.lines().map(|line| Line::from(visible_text(line))));
            frame.render_widget(
                Paragraph::new(lines)
                    .wrap(Wrap { trim: false })
                    .block(panel("")),
                body,
            );
            draw_footer(frame, footer, "b tasks · Esc back", pending, status);
            return;
        }
        let selected = self.cursor.selected().unwrap_or_default();
        if let WorkResult::HostNow(capture) = &self.data {
            let view = host::current_present(capture.as_deref(), &self.host_filter);
            let body = if self.host_inspection.is_none()
                && let Some(label) = self.host_filter.field("Filter page:", body.width)
            {
                let [query, rest] =
                    Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(body);
                frame.render_widget(Paragraph::new(label).style(label_style()), query);
                rest
            } else {
                body
            };
            frame.render_widget(
                Paragraph::new(format!(" Agenturm / {}", view.table.spec.title))
                    .style(heading_style()),
                header,
            );
            let keys = if let Some(inspection) = &mut self.host_inspection {
                let page = usize::from(body.height.saturating_sub(2)).max(1);
                let limit = view.table.inspection_limit(selected, body.width, page);
                self.host_inspection_bounds = (page, limit);
                inspection.clamp(limit);
                view.table.draw_expanded(frame, body, selected, inspection);
                "↑↓ scroll · PgUp/PgDn · Esc processes"
            } else {
                view.table.draw(frame, body, selected);
                view.keys
            };
            draw_footer(frame, footer, keys, pending, status);
            return;
        }
        if let WorkResult::HostHistory(page) | WorkResult::HostInventory(page) = &self.data {
            let view = self.host_level.present(
                page,
                &self.host_filter,
                matches!(self.data, WorkResult::HostInventory(_)),
            );
            let body = if matches!(self.host_level, host::HostLevel::Processes(_))
                && let Some(label) = self.host_filter.field("Filter page:", body.width)
            {
                let [query, rest] =
                    Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(body);
                frame.render_widget(Paragraph::new(label).style(label_style()), query);
                rest
            } else {
                body
            };
            frame.render_widget(
                Paragraph::new(format!(" Agenturm / {}", view.table.spec.title))
                    .style(heading_style()),
                header,
            );
            view.table.draw(frame, body, selected);
            draw_footer(frame, footer, view.keys, pending, status);
            return;
        }
        let (title, keys, options, details, empty): (
            &str,
            String,
            Vec<String>,
            Vec<Line<'static>>,
            &str,
        ) = match &self.data {
            WorkResult::Evaluations(page) => (
                page.title(),
                page.keys(selected).to_owned(),
                page.row_labels(),
                page.details(selected),
                page.empty(),
            ),
            WorkResult::ReviewNotes { session, items } => (
                "Review decisions",
                "e new · ↑↓ select · PgUp/PgDn read · Esc review".to_owned(),
                items
                    .iter()
                    .map(|item| {
                        let scope = if item.read_incarnation != session.snapshot_id.incarnation() {
                            "Prior history evidence"
                        } else if item.version == session.review_version {
                            "Current evidence"
                        } else {
                            "Other evidence version"
                        };
                        format!("{scope} · {}", item.note.lines().next().unwrap_or_default())
                    })
                    .collect(),
                items
                    .get(selected)
                    .map(|item| {
                        let mut details = vec![Line::from(format!(
                            "Evidence receipt {} · {} observations",
                            item.version.receipt_sequence, item.version.retained_observations,
                        ))];
                        details
                            .extend(item.note.lines().map(|line| Line::from(visible_text(line))));
                        details
                    })
                    .unwrap_or_default(),
                "No decision notes for this session",
            ),
            WorkResult::Tasks { items, older } => {
                let indices = self.task_indices();
                let mut duplicate_counts =
                    std::collections::BTreeMap::<(String, String), usize>::new();
                for index in &indices {
                    if let Some(item) = items.get(*index) {
                        *duplicate_counts
                            .entry((item.title.clone(), task_owner_summary(item, labels)))
                            .or_default() += 1;
                    }
                }
                let options = indices
                    .iter()
                    .filter_map(|index| items.get(*index))
                    .map(|item| {
                        let owner = task_owner_summary(item, labels);
                        let duplicate = duplicate_counts
                            .get(&(item.title.clone(), owner.clone()))
                            .copied()
                            .unwrap_or(0)
                            > 1;
                        format!(
                            "{} · {} · {}{}",
                            if item.completed { "Done" } else { "Open" },
                            owner,
                            crate::human_task_title(&item.title),
                            if duplicate {
                                format!(" · #{}", item.id)
                            } else {
                                String::new()
                            },
                        )
                    })
                    .collect();
                let keys = if indices.is_empty() {
                    "n new · N blank · / search\no handoffs · ? help".to_owned()
                } else if older.is_some() {
                    "e edit · c done · p brief · v decisions · r runs\nl link · h handoff · / search · ] older · ? help"
                        .to_owned()
                } else {
                    "e edit · c done · p brief · v decisions · r runs\nl link · h handoff · / search · ? help"
                        .to_owned()
                };
                let details = self
                    .task_at(selected)
                    .map(|task| {
                        task_details(
                            task,
                            labels,
                            self.task_next_actions.get(&task.id).map(String::as_str),
                        )
                    })
                    .unwrap_or_default();
                (
                    if self.task_search.active() {
                        "Saved tasks · filtered page"
                    } else {
                        "Saved tasks"
                    },
                    keys,
                    options,
                    details,
                    if self.task_search.active() {
                        "No task on this page matches the search · Ctrl+A clears the draft, Esc clears the filter"
                    } else {
                        "No saved tasks"
                    },
                )
            }
            WorkResult::Handoffs { items, older } => (
                "Handoffs",
                if items.is_empty() {
                    "b tasks · ? help".to_owned()
                } else if older.is_some() {
                    "e edit · x preview · Del delete · ] older\nb tasks · ? help".to_owned()
                } else {
                    "e edit · x preview · Del delete\nb tasks · ? help".to_owned()
                },
                items
                    .iter()
                    .map(|item| {
                        format!(
                            "#{}  {} → {}",
                            item.id,
                            owner_label_with_project(
                                &item.from,
                                labels,
                                item.from_project.as_deref()
                            ),
                            owner_label_with_project(&item.to, labels, item.to_project.as_deref()),
                        )
                    })
                    .collect(),
                items
                    .get(selected)
                    .map(|item| handoff_details(item, labels))
                    .unwrap_or_default(),
                "No saved handoffs",
            ),
            WorkResult::TaskLinks { items, .. } => (
                "Linked sessions and runs",
                if items.is_empty() {
                    "b tasks · Esc back".to_owned()
                } else {
                    "b tasks · Del unlink · ↑↓ select · Esc back".to_owned()
                },
                items
                    .iter()
                    .map(|item| {
                        format!(
                            "{} · {}",
                            labels.request_context(item),
                            if item.turn.is_some() {
                                "Turn"
                            } else {
                                "Session"
                            },
                        )
                    })
                    .collect(),
                items
                    .get(selected)
                    .map(|item| anchor_details(item, labels))
                    .unwrap_or_default(),
                "No additional links",
            ),
            WorkResult::TaskWorkspace { .. } => return,
            WorkResult::AttentionRequests(items) => (
                "Pending requests",
                if items.is_empty() {
                    "Esc back".to_owned()
                } else {
                    "Enter inspect · r mark seen · ↑↓ select · Esc back".to_owned()
                },
                items
                    .iter()
                    .map(|item| request_summary(item, labels))
                    .collect(),
                items
                    .get(selected)
                    .map(|item| request_details(item, labels))
                    .unwrap_or_default(),
                "No eligible pending requests",
            ),
            WorkResult::Workflow { items, partial, .. } => {
                let keys = if let Some(item) = items.get(selected) {
                    let mut line_one = vec!["Enter inspect", "r seen", "R refresh"];
                    if item.owner.worker.is_none() {
                        line_one.push("l locate");
                        line_one.push("c copy resume");
                    }
                    let mut line_two = vec!["Tab incidents", "S settings"];
                    if self
                        .workflow_delivery(selected)
                        .is_some_and(|delivery| delivery.state.retryable())
                    {
                        line_two.push("T retry delivery");
                    }
                    line_two.push("Esc back");
                    format!("{}\n{}", line_one.join(" · "), line_two.join(" · "))
                } else {
                    "R refresh · Tab incidents · S settings · Esc back".to_owned()
                };
                (
                    if *partial {
                        "Workflow requests · recent history"
                    } else {
                        "Workflow requests"
                    },
                    keys,
                    items
                        .iter()
                        .map(|item| request_summary(item, labels))
                        .collect(),
                    items
                        .get(selected)
                        .map(|item| request_details(item, labels))
                        .unwrap_or_default(),
                    if *partial {
                        "No pending requests on this partial page"
                    } else {
                        "No pending requests in loaded history"
                    },
                )
            }
            WorkResult::Prompts(items) => (
                "Prompts",
                if items.is_empty() {
                    "Esc back".to_owned()
                } else {
                    "Enter reveal · ↑↓ select · Esc back".to_owned()
                },
                items
                    .iter()
                    .map(|item| {
                        format!(
                            "User message · {} · {}",
                            workspace::age(item.timestamp),
                            labels.request_context(&item.anchor)
                        )
                    })
                    .collect(),
                items
                    .get(selected)
                    .map(|item| anchor_details(&item.anchor, labels))
                    .unwrap_or_default(),
                "No prompt references for this exact session. Collection must record a user turn before its text can be read.",
            ),
            WorkResult::TelemetrySpans(spans) => (
                "Captured span text",
                if spans.is_empty() {
                    "Esc traces".to_owned()
                } else {
                    "Enter reveal · ↑↓ select · Esc traces".to_owned()
                },
                spans
                    .iter()
                    .map(|span| format!("{} · span {}", span.source_id.as_str(), span.span_id))
                    .collect(),
                spans
                    .get(selected)
                    .map(|span| {
                        let mut detail = vec![
                            Line::from(format!("Trace  {}", span.trace_id)),
                            Line::from(format!("Session  {}", span.session_id)),
                        ];
                        if let Some(source) = &span.native_source_id {
                            detail.push(Line::from(format!("Native source  {source}")));
                        }
                        if let Some(turn) = &span.turn_id {
                            detail.push(Line::from(format!("Turn  {turn}")));
                        }
                        if let Some(worker) = &span.worker_id {
                            detail.push(Line::from(format!("Worker  {worker}")));
                        }
                        detail
                    })
                    .unwrap_or_default(),
                "No spans in the loaded trace page",
            ),
            WorkResult::HostHistory(_)
            | WorkResult::HostInventory(_)
            | WorkResult::HostNow(_)
            | WorkResult::Investigation(_)
            | WorkResult::InvestigationTurns { .. }
            | WorkResult::ReviewDocument { .. }
            | WorkResult::ReviewExcerpts { .. }
            | WorkResult::TaskDraft { .. }
            | WorkResult::TaskBrief { .. }
            | WorkResult::TaskDecisions { .. }
            | WorkResult::TaskPage { .. }
            | WorkResult::HandoffPreview { .. }
            | WorkResult::WorkflowAlerts(_)
            | WorkResult::WorkflowSettings { .. }
            | WorkResult::StorageSettings { .. }
            | WorkResult::StorageCleanupPreview { .. }
            | WorkResult::StorageProfileChanged { .. }
            | WorkResult::WorkflowResume(_)
            | WorkResult::WorkflowDeliveryUpdated(_)
            | WorkResult::Seen(_)
            | WorkResult::PromptHistory(_)
            | WorkResult::Conversation(_)
            | WorkResult::RequestActions { .. }
            | WorkResult::RequestStatus { .. }
            | WorkResult::ChangeDiff { .. }
            | WorkResult::Status(_) => return,
        };
        frame.render_widget(
            Paragraph::new(format!(" Agenturm / {title}")).style(heading_style()),
            header,
        );
        let body = if let Some(field) = self.task_search.field("Filter page:", body.width) {
            let [query, rest] =
                Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(body);
            frame.render_widget(Paragraph::new(field), query);
            rest
        } else {
            body
        };
        let [list, detail] = if body.width >= 96 && !options.is_empty() {
            crate::components::columns(frame, body, Constraint::Percentage(52))
        } else {
            Layout::vertical([Constraint::Percentage(55), Constraint::Percentage(45)]).areas(body)
        };
        let options: Vec<String> = options;
        if options.is_empty() {
            let mut lines = vec![Line::from(empty)];
            if matches!(self.data, WorkResult::Evaluations(_)) {
                lines.push(Line::default());
                lines.extend(details);
            }
            frame.render_widget(
                Paragraph::new(lines)
                    .wrap(Wrap { trim: false })
                    .block(panel("")),
                body,
            );
        } else {
            let items = options
                .into_iter()
                .enumerate()
                .map(|(index, text)| ListItem::new(visible_text(&text)).style(theme::row(index)));
            frame.render_stateful_widget(
                List::new(items)
                    .block(panel(title))
                    .highlight_symbol("› ")
                    .highlight_style(selection_style()),
                list,
                &mut self.cursor,
            );
            let paragraph = if self.scrollable_details() {
                let details = wrap_review_note(details, detail);
                self.review_note_scroll = self
                    .review_note_scroll
                    .min(note_scroll_limit(details.len(), detail));
                Paragraph::new(details).scroll((self.review_note_scroll, 0))
            } else {
                Paragraph::new(details).wrap(Wrap { trim: false })
            };
            let title = self.workflow_delivery(selected).map(|delivery| {
                format!(
                    "Details · Delivery {} · attempt {} · policy r{}",
                    delivery_label(delivery.state),
                    delivery.attempt,
                    delivery.policy_revision
                )
            });
            frame.render_widget(
                paragraph.block(panel(title.as_deref().unwrap_or("Details"))),
                detail,
            );
        }
        draw_footer(frame, footer, &keys, pending, status);
    }
}

/// Local validation for a new export directory, shared by the export forms.
/// Existing entries (including symlinks) are refused so an unconfirmed or
/// repeated submission never overwrites or writes into an existing path.
pub(crate) fn validate_export_directory(directory: &str) -> Result<(), &'static str> {
    let directory = directory.trim();
    if directory.is_empty() {
        return Err("Enter a new export directory");
    }
    let path = std::path::Path::new(directory);
    if path.file_name().is_none()
        || path.components().next_back().is_none_or(|part| {
            matches!(
                part,
                std::path::Component::CurDir
                    | std::path::Component::ParentDir
                    | std::path::Component::RootDir
            )
        })
    {
        return Err("Enter a new directory ending with a folder name");
    }
    if std::fs::symlink_metadata(path).is_ok() {
        return Err("Destination already exists · choose a new directory");
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    match std::fs::metadata(parent) {
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => Err("Parent path is not a directory"),
        Err(_) => Err("Parent directory does not exist"),
    }
}

fn wrap_review_note(lines: Vec<Line<'_>>, area: Rect) -> Vec<Line<'static>> {
    let width = usize::from(area.width.saturating_sub(2).max(1));
    lines
        .into_iter()
        .flat_map(|line| wrap_display_width(&line.to_string(), width))
        .map(Line::from)
        .collect()
}

fn note_scroll_limit(rows: usize, area: Rect) -> u16 {
    let visible = usize::from(area.height.saturating_sub(2).max(1));
    rows.saturating_sub(visible).try_into().unwrap_or(u16::MAX)
}

fn draw_footer(frame: &mut Frame, area: Rect, keys: &str, pending: bool, status: Option<&str>) {
    let status = status.map(visible_text);
    let notice = match status.as_deref() {
        Some(message) => Line::styled(message, theme::muted()),
        None if pending => Line::styled("Loading…", theme::muted()),
        None => crate::components::legend("↑↓ select · q quit", area),
    };
    let lines = keys
        .lines()
        .map(|line| crate::components::legend(line, area))
        .chain([notice])
        .collect::<Vec<_>>();
    frame.render_widget(Paragraph::new(lines).style(theme::footer()), area);
}

fn task_project_basename(path: &str) -> Option<String> {
    let path = path.trim().trim_end_matches(['/', '\\']);
    if path.is_empty() {
        return None;
    }
    std::path::Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

fn task_owner_summary(task: &TaskEntry, labels: &command_center::CatalogLabels) -> String {
    let Some(anchor) = &task.anchor else {
        return "Unlinked".into();
    };
    let runtime = labels.owner_provider(&anchor.source);
    let project = labels.owner_project(anchor).map(str::to_owned).or_else(|| {
        task.workspace_directory
            .as_deref()
            .and_then(task_project_basename)
    });
    match project {
        Some(project) => format!("{project} · {runtime}"),
        None => runtime,
    }
}

fn owner_label_with_project(
    owner: &WorkAnchor,
    labels: &command_center::CatalogLabels,
    fallback_project: Option<&str>,
) -> String {
    let context = labels.owner_context(owner);
    if labels.owner_project(owner).is_some() {
        return context;
    }
    match fallback_project {
        Some(project) if !context.ends_with(project) => format!("{context} · {project}"),
        _ => context,
    }
}

fn task_details(
    task: &TaskEntry,
    labels: &command_center::CatalogLabels,
    next_action: Option<&str>,
) -> Vec<Line<'static>> {
    let mut details = match &task.anchor {
        Some(anchor) => vec![
            Line::from(format!(
                "Status · {}",
                if task.completed { "Done" } else { "Open" }
            )),
            Line::from("Owner"),
            Line::from(visible_text(&labels.owner_context(anchor))),
            Line::from(format!(
                "Project/runtime  {}",
                visible_text(&task_owner_summary(task, labels))
            )),
        ],
        None => vec![Line::from(if task.completed {
            "Done · Unlinked task"
        } else {
            "Open · Unlinked task"
        })],
    };
    if !task.note.trim().is_empty() {
        details.push(Line::from("Notes"));
        details.extend(task.note.lines().map(|line| Line::from(visible_text(line))));
    }
    if let Some(next) = next_action.filter(|next| !next.trim().is_empty()) {
        details.push(Line::from("Next step"));
        details.extend(next.lines().map(|line| Line::from(visible_text(line))));
    }
    details
}

fn handoff_details(
    handoff: &HandoffEntry,
    labels: &command_center::CatalogLabels,
) -> Vec<Line<'static>> {
    let mut lines = vec![
        Line::from(format!(
            "From  {}",
            owner_label_with_project(&handoff.from, labels, handoff.from_project.as_deref())
        )),
        Line::from(format!(
            "To    {}",
            owner_label_with_project(&handoff.to, labels, handoff.to_project.as_deref())
        )),
    ];
    lines.extend(
        handoff
            .note
            .lines()
            .map(|line| Line::from(visible_text(line))),
    );
    lines
}

fn request_summary(request: &RequestEntry, labels: &command_center::CatalogLabels) -> String {
    let action = command_center::request_label(request);
    let owner = labels.request_context(&request.owner);
    let seen = if request.seen { " · seen" } else { "" };
    format!(
        "{action} · {owner}{seen} · {}",
        workspace::age(request.timestamp)
    )
}

fn request_details(
    request: &RequestEntry,
    labels: &command_center::CatalogLabels,
) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from("Observed owner")];
    lines.extend(anchor_details(&request.owner, labels));
    lines.push(Line::from(format!(
        "{} · {}",
        command_center::request_label(request),
        workspace::age(request.timestamp)
    )));
    lines.push(Line::from(if request.seen {
        "Seen locally · seen does not resolve or approve this request"
    } else {
        "Pending · awaiting a response in the native agent terminal"
    }));
    if let Some(command) = request.command.as_deref() {
        lines.push(Line::from("Recorded command"));
        lines.extend(command.lines().map(|line| Line::from(visible_text(line))));
    }
    lines.push(Line::from("Respond in the native agent terminal."));
    lines
}

fn anchor_details(
    anchor: &WorkAnchor,
    labels: &command_center::CatalogLabels,
) -> Vec<Line<'static>> {
    vec![Line::from(visible_text(&labels.request_context(anchor)))]
}

fn draft_text(
    draft: &Draft,
    labels: &command_center::CatalogLabels,
    width: u16,
) -> (&'static str, Vec<Line<'static>>) {
    match draft {
        Draft::ReviewNote { session, note } => {
            let mut lines = vec![Line::from(format!(
                "{} · evidence receipt {}",
                labels.request_context(&WorkAnchor::from(session)),
                session.review_version.receipt_sequence,
            ))];
            lines.extend(note.lines().map(|line| Line::from(visible_text(line))));
            (" New review decision", lines)
        }
        Draft::Task {
            title,
            note,
            editing_note,
            ..
        } => {
            let mut lines = vec![
                crate::components::field("Title", title, "task title", !*editing_note, width),
                Line::styled(
                    if *editing_note {
                        "› Notes"
                    } else {
                        "  Notes"
                    },
                    label_style(),
                ),
            ];
            lines.extend(note.lines().map(|line| Line::from(visible_text(line))));
            (" Saved task", lines)
        }
        Draft::Capture { directory, .. } => (
            " Capture Git workspace",
            vec![
                crate::components::field("Directory", directory, "repository path", true, width),
                Line::from("Capture reads the selected Git repository."),
            ],
        ),
        Draft::Delete { id, handoff, label } => {
            let kind = if *handoff { "handoff" } else { "task" };
            (
                " Confirm deletion",
                vec![
                    Line::from(format!(
                        "Delete saved {kind} #{id} · {}?",
                        visible_text(label)
                    )),
                    Line::from("This removes the saved entry and cannot be undone."),
                ],
            )
        }
        Draft::Handoff {
            id,
            from,
            to,
            from_project,
            to_project,
            note,
        } => {
            let mut lines = vec![
                Line::from(format!(
                    "From  {}",
                    owner_label_with_project(from, labels, from_project.as_deref())
                )),
                Line::from(format!(
                    "To    {}",
                    owner_label_with_project(to, labels, to_project.as_deref())
                )),
                Line::from("› Handoff note · remaining work"),
            ];
            lines.extend(note.lines().map(|line| Line::from(visible_text(line))));
            (
                if id.is_some() {
                    " Edit handoff"
                } else {
                    " New handoff"
                },
                lines,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> event::KeyEvent {
        event::KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn user_prompt_delivery_does_not_wait_for_display_acknowledgement() {
        use std::io::Write;

        let (mut delivery, receiver) = prompt_channel(PromptKind::User);
        delivery
            .write_all(&serde_json::to_vec("local prompt").unwrap())
            .unwrap();
        delivery.flush().unwrap();
        let frame = receiver.frames.try_recv().unwrap();
        assert_eq!(
            serde_json::from_slice::<String>(&frame).unwrap(),
            "local prompt"
        );
    }

    fn tasks() -> WorkResult {
        WorkResult::Tasks {
            items: vec![
                TaskEntry {
                    id: 1,
                    revision: 4,
                    anchor: Some(WorkAnchor {
                        source: "harness.codex".into(),
                        session: "payments-api".into(),
                        worker: None,
                        turn: None,
                    }),
                    title: "Payments API follow-up".into(),
                    note: "check retries".into(),
                    completed: false,
                    workspace_directory: None,
                },
                TaskEntry {
                    id: 2,
                    revision: 8,
                    anchor: None,
                    title: "Agenturm docs".into(),
                    note: String::new(),
                    completed: false,
                    workspace_directory: None,
                },
            ],
            older: Some(9),
        }
    }

    #[test]
    fn task_search_is_page_local_and_preserves_the_selected_identity() {
        let mut work = Workbench::new(tasks(), None);
        let _ = work.key(key(KeyCode::Char('/')));
        for ch in "payments".chars() {
            let _ = work.key(key(KeyCode::Char(ch)));
        }
        let _ = work.key(key(KeyCode::Enter));
        assert_eq!(work.task_indices(), vec![0]);
        assert_eq!(work.task_at(0).unwrap().id, 1);
        assert_eq!(work.len(), 1);
        let _ = work.key(key(KeyCode::Char('/')));
        let _ = work.key(key(KeyCode::Esc));
        let _ = work.key(key(KeyCode::Esc));
        assert_eq!(work.task_indices(), vec![0, 1]);
        assert_eq!(
            work.task_search.label(),
            None,
            "Esc clears the committed page filter"
        );
    }

    #[test]
    fn task_brief_and_decisions_carry_the_read_revision_and_guard_dirty_drafts() {
        let mut work = Workbench::new(tasks(), None);
        assert!(
            work.task_at(0).is_some(),
            "selected task exists before brief"
        );
        assert!(matches!(
            work.key(key(KeyCode::Char('p'))),
            WorkInput::Command(WorkCommand::TaskBrief(1))
        ));
        work.apply(WorkResult::TaskBrief {
            id: 1,
            revision: Some(4),
            intent: "ship".into(),
            acceptance_criteria: String::new(),
            constraints: String::new(),
            open_questions: String::new(),
            next_action: String::new(),
        });
        let brief = work.task_brief.as_ref().unwrap();
        assert_eq!(brief.id, 1);
        assert_eq!(brief.revision, Some(4));
        let _ = work.key(key(KeyCode::Char('x')));
        let _ = work.key(key(KeyCode::Esc));
        assert!(work.task_brief.as_ref().unwrap().dirty_confirm);
        let _ = work.key(key(KeyCode::Esc));
        assert!(work.task_brief.is_none());

        assert!(matches!(
            work.key(key(KeyCode::Char('v'))),
            WorkInput::Command(WorkCommand::TaskDecisions(1))
        ));
        work.apply(WorkResult::TaskDecisions {
            id: 1,
            revision: Some(4),
            items: vec![TaskDecisionEntry {
                id: 9,
                kind: "accepted".into(),
                text: "ship it".into(),
                rationale: String::new(),
                scope: String::new(),
                supersedes: None,
            }],
        });
        let decisions = work.task_decisions.as_ref().unwrap();
        assert_eq!(decisions.id, 1);
        assert_eq!(decisions.revision, Some(4));
        let _ = work.key(key(KeyCode::Char('n')));
        assert_eq!(work.decision_draft.as_ref().unwrap().kind, "accepted");
        let _ = work.key(key(KeyCode::Char('r')));
        let _ = work.key(key(KeyCode::Char('x')));
        assert_eq!(work.decision_draft.as_ref().unwrap().kind, "accepted");
        let _ = work.key(event::KeyEvent::new(
            KeyCode::Char('k'),
            KeyModifiers::CONTROL,
        ));
        assert_eq!(work.decision_draft.as_ref().unwrap().kind, "rejected");
        let _ = work.key(event::KeyEvent::new(
            KeyCode::Char('s'),
            KeyModifiers::CONTROL,
        ));
        assert!(matches!(
            work.decision_draft
                .as_ref()
                .map(|draft| draft.text.as_str()),
            Some("rx")
        ));
        let _ = work.key(key(KeyCode::Esc));
        assert!(work.decision_draft.as_ref().unwrap().dirty_confirm);
        let _ = work.key(key(KeyCode::Esc));
        assert!(work.decision_draft.is_none());
    }

    #[test]
    fn handoff_preview_owns_copy_and_export_and_keeps_the_form_on_failure() {
        let anchor = |session: &str| WorkAnchor {
            source: "harness.codex".into(),
            session: session.into(),
            worker: None,
            turn: None,
        };
        let mut work = Workbench::new(
            WorkResult::HandoffPreview {
                id: 3,
                format: "markdown".into(),
                text: "# Task 3 handoff".into(),
                from: anchor("source-session"),
                from_project: Some("payments-web".into()),
                to: anchor("target-session"),
                to_project: Some("payments-api".into()),
            },
            None,
        );
        assert!(work.handoff_preview.is_some());
        let copied = work.key(key(KeyCode::Char('c')));
        assert!(matches!(copied, WorkInput::Copy(text) if text.contains("Task 3")));
        let _ = work.key(key(KeyCode::Char('x')));
        assert!(work.handoff_export.is_some());
        assert!(matches!(work.key(key(KeyCode::Esc)), WorkInput::None));
        assert!(work.handoff_export.is_none());
        assert!(work.handoff_preview.is_some());
    }

    fn render(work: &mut Workbench, width: u16, height: u16, status: Option<&str>) -> String {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                work.draw(
                    frame,
                    frame.area(),
                    false,
                    status,
                    &command_center::CatalogLabels::default(),
                )
            })
            .unwrap();
        terminal.backend().to_string()
    }

    #[test]
    fn empty_decisions_offer_add_and_back_without_selection_actions() {
        let mut work = Workbench::new(tasks(), None);
        work.apply(WorkResult::TaskDecisions {
            id: 1,
            revision: Some(4),
            items: vec![],
        });
        for (width, height) in [(60, 18), (80, 24), (120, 30)] {
            let frame = render(&mut work, width, height, None);
            assert!(frame.contains("No decisions recorded"));
            assert!(frame.contains("n Add"));
            assert!(frame.contains("Esc Back"));
            for forbidden in [
                "supersede",
                "Supersede",
                "↑↓ versions",
                "↑↓ select",
                "· s ",
                "s supersede",
            ] {
                assert!(!frame.contains(forbidden), "{forbidden} in {frame}");
            }
        }
        let _ = work.key(key(KeyCode::Char('s')));
        assert!(work.decision_draft.is_none());
        let _ = work.key(key(KeyCode::Char('n')));
        assert!(work.decision_draft.is_some());
        let _ = work.key(key(KeyCode::Esc));
        let _ = work.key(key(KeyCode::Esc));
        assert_eq!(work.task_at(0).unwrap().id, 1);
    }

    #[test]
    fn task_search_matches_workspace_directory_not_only_title() {
        let task = |id: u64, workspace: &str| TaskEntry {
            id,
            revision: 1,
            anchor: Some(WorkAnchor {
                source: "harness.pi.fixture".into(),
                session: "shared".into(),
                worker: None,
                turn: None,
            }),
            title: "Checkout review".into(),
            note: String::new(),
            completed: false,
            workspace_directory: Some(workspace.into()),
        };
        let mut work = Workbench::new(
            WorkResult::Tasks {
                items: vec![task(1, "/work/payments-web"), task(2, "/work/payments-api")],
                older: None,
            },
            None,
        );
        let _ = work.key(key(KeyCode::Char('/')));
        for ch in "payments-api".chars() {
            let _ = work.key(key(KeyCode::Char(ch)));
        }
        let _ = work.key(key(KeyCode::Enter));
        assert_eq!(work.task_indices(), vec![1]);
        assert_eq!(work.task_at(0).unwrap().id, 2);
    }

    #[test]
    fn request_and_prompt_frames_hide_identity_without_changing_the_selected_record() {
        let owner = WorkAnchor {
            source: "harness.codex".into(),
            session: "f103bb8d-225e-42ca-a6fd-c46e60bafbd0".into(),
            worker: None,
            turn: Some("opaque-turn-4189".into()),
        };
        let request = RequestEntry {
            owner: owner.clone(),
            event_id: "b73e99065809aee865a75e8a9d87356c".into(),
            revision: 2,
            timestamp: 0,
            reason: "approval".into(),
            kind: None,
            command: None,
            seen: false,
            proof: RequestProof {
                snapshot_id: 23.into(),
                history_identity: Some("opaque-history-885".into()),
            },
        };
        let mut workflow = Workbench::new(
            WorkResult::Workflow {
                items: vec![request.clone()],
                partial: false,
                deliveries: vec![],
            },
            None,
        );
        let prompt = PromptEntry {
            anchor: owner.clone(),
            event_id: request.event_id.clone(),
            revision: request.revision,
            timestamp: request.timestamp,
            snapshot_id: Some(request.proof.snapshot_id),
            history_identity: request.proof.history_identity.clone(),
        };
        let mut prompts = Workbench::new(WorkResult::Prompts(vec![prompt.clone()]), None);
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let request_frame = render(&mut workflow, width, height, Some("Request changed"));
            let prompt_frame = render(&mut prompts, width, height, None);
            assert!(request_frame.contains("Approval requested"));
            assert!(request_frame.contains("Request changed"));
            assert!(prompt_frame.contains("User message"));
            for text in [&request_frame, &prompt_frame] {
                assert!(text.contains("Codex session"));
                for identity in [
                    owner.source.as_str(),
                    owner.session.as_str(),
                    owner.turn.as_deref().unwrap(),
                    request.event_id.as_str(),
                ] {
                    assert!(!text.contains(identity), "leaked {identity}: {text}");
                }
            }
        }
        assert!(matches!(
            workflow.key(key(KeyCode::Char('l'))),
            WorkInput::Command(WorkCommand::Locate(selected)) if selected == request
        ));
        assert!(matches!(
            prompts.key(key(KeyCode::Enter)),
            WorkInput::Reveal(selected) if selected == prompt
        ));

        let mut task = Workbench::new(
            WorkResult::Tasks {
                items: vec![TaskEntry {
                    id: 1,
                    revision: 0,
                    anchor: Some(owner.clone()),
                    title: "Follow up".into(),
                    note: owner.session.clone(),
                    completed: false,
                    workspace_directory: None,
                }],
                older: None,
            },
            None,
        );
        let text = render(&mut task, 120, 32, None);
        assert_eq!(text.matches(&owner.session).count(), 1, "{text}");
    }

    #[test]
    fn handoff_destination_and_collision_are_visible_instead_of_the_preview() {
        let anchor = |session: &str| WorkAnchor {
            source: "harness.codex".into(),
            session: session.into(),
            worker: None,
            turn: None,
        };
        let destination =
            std::env::temp_dir().join(format!("ux31g-handoff-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&destination);
        let destination_text = destination.to_string_lossy().into_owned();
        let mut work = Workbench::new(
            WorkResult::HandoffPreview {
                id: 3,
                format: "markdown".into(),
                text: "PREVIEW_BODY".into(),
                from: anchor("source-session"),
                from_project: Some("payments-web".into()),
                to: anchor("target-session"),
                to_project: Some("payments-api".into()),
            },
            None,
        );
        work.key(key(KeyCode::Char('x')));
        for ch in destination_text.chars() {
            work.key(key(KeyCode::Char(ch)));
        }
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let text = render(&mut work, width, height, Some("AlreadyExists"));
            assert!(text.contains(&destination_text), "{text}");
            assert!(text.contains("AlreadyExists"));
            assert!(text.contains("payments-api"), "recipient named: {text}");
            assert!(!text.contains("PREVIEW_BODY"));
        }
        assert!(
            matches!(work.key(key(KeyCode::Enter)), WorkInput::Command(WorkCommand::ExportHandoffAs { id: 3, directory }) if directory == destination_text)
        );
        // Invalid or colliding destinations keep the typed draft in place.
        work.handoff_export.as_mut().unwrap().directory = "/".into();
        assert!(matches!(work.key(key(KeyCode::Enter)), WorkInput::None));
        assert_eq!(work.handoff_export.as_ref().unwrap().directory, "/");
        assert!(work.handoff_export.as_ref().unwrap().message.is_some());
        let existing = std::env::temp_dir();
        work.handoff_export.as_mut().unwrap().directory = existing.to_string_lossy().into_owned();
        assert!(matches!(work.key(key(KeyCode::Enter)), WorkInput::None));
        assert_eq!(
            work.handoff_export.as_ref().unwrap().directory,
            existing.to_string_lossy()
        );
        assert!(
            work.handoff_export
                .as_ref()
                .unwrap()
                .message
                .unwrap_or_default()
                .contains("already exists")
        );
    }

    #[test]
    fn decision_fields_keep_literal_words_and_success_rebases_to_the_saved_revision() {
        let mut work = Workbench::new(tasks(), None);
        work.apply(WorkResult::TaskDecisions {
            id: 1,
            revision: Some(4),
            items: vec![],
        });
        work.key(key(KeyCode::Char('n')));
        for _ in 0..3 {
            for ch in "rare".chars() {
                work.key(key(KeyCode::Char(ch)));
            }
            work.key(key(KeyCode::Tab));
        }
        let draft = work.decision_draft.as_ref().unwrap();
        assert_eq!(
            (&*draft.text, &*draft.rationale, &*draft.scope),
            ("rare", "rare", "rare")
        );
        assert_eq!(draft.kind, "accepted");
        assert!(
            matches!(work.key(event::KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)),
            WorkInput::Command(WorkCommand::AddTaskDecision { expected_revision: Some(4), text, .. }) if text == "rare")
        );
        work.apply(WorkResult::TaskDecisions {
            id: 1,
            revision: Some(5),
            items: vec![TaskDecisionEntry {
                id: 7,
                kind: "accepted".into(),
                text: "rare".into(),
                rationale: "rare".into(),
                scope: "rare".into(),
                supersedes: None,
            }],
        });
        assert!(work.decision_draft.is_none());
        work.key(key(KeyCode::Char('s')));
        assert_eq!(work.decision_draft.as_ref().unwrap().revision, Some(5));
        work.key(event::KeyEvent::new(
            KeyCode::Char('k'),
            KeyModifiers::CONTROL,
        ));
        work.key(key(KeyCode::Esc));
        assert!(
            work.decision_draft.as_ref().unwrap().dirty_confirm,
            "kind-only changes are authored changes too"
        );
    }

    #[test]
    fn excerpt_draft_replaces_the_chooser_without_persisting_or_repeating_creation() {
        let anchor = WorkAnchor {
            source: "harness.fixture".into(),
            session: "session".into(),
            worker: None,
            turn: None,
        };
        let mut work = Workbench::new(
            WorkResult::ReviewExcerpts {
                anchor: anchor.clone(),
                items: vec![ReviewExcerpt {
                    kind: "check".into(),
                    label: "Check retries".into(),
                    source: "event revision 0".into(),
                }],
            },
            None,
        );
        // Explicit selection is required: Enter alone must not draft private
        // excerpts, Space includes the focused excerpt first.
        assert!(matches!(work.key(key(KeyCode::Enter)), WorkInput::None));
        assert!(matches!(work.key(key(KeyCode::Char(' '))), WorkInput::None));
        assert!(matches!(
            work.key(key(KeyCode::Enter)),
            WorkInput::Command(WorkCommand::DraftReviewTask { .. })
        ));
        work.apply(WorkResult::TaskDraft {
            id: None,
            revision: None,
            anchor: Some(anchor),
            title: "Excerpt · Check retries".into(),
            note: "check · Check retries".into(),
        });
        assert!(work.review_excerpts.is_none());
        assert!(matches!(work.draft, Some(Draft::Task { id: None, .. })));
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            assert!(render(&mut work, width, height, None).contains("Check retries"));
        }
        assert!(matches!(work.key(key(KeyCode::Enter)), WorkInput::None));
    }

    fn test_anchor(session: &str) -> WorkAnchor {
        WorkAnchor {
            source: "harness.codex.fixture".into(),
            session: session.into(),
            worker: None,
            turn: None,
        }
    }

    #[test]
    fn handoffs_empty_list_hides_edit_delete_preview_and_paging_keys() {
        let mut empty = Workbench::new(
            WorkResult::Handoffs {
                items: Vec::new(),
                older: Some(9),
            },
            None,
        );
        for (width, height) in [(60, 18), (80, 24), (120, 32)] {
            let frame = render(&mut empty, width, height, None);
            assert!(frame.contains("No saved handoffs"), "{frame}");
            assert!(frame.contains("b tasks"), "{frame}");
            for forbidden in ["e edit", "x preview", "Del delete", "] older"] {
                assert!(!frame.contains(forbidden), "{forbidden} in {frame}");
            }
        }
        for code in [KeyCode::Char('e'), KeyCode::Char('x'), KeyCode::Delete] {
            assert!(matches!(empty.key(key(code)), WorkInput::None));
            assert!(empty.draft.is_none() && empty.handoff_preview.is_none());
        }
        let mut listed = Workbench::new(
            WorkResult::Handoffs {
                items: vec![HandoffEntry {
                    id: 4,
                    from: test_anchor("from"),
                    to: test_anchor("to"),
                    from_project: Some("web".into()),
                    to_project: Some("api".into()),
                    note: "finish tests".into(),
                }],
                older: Some(2),
            },
            None,
        );
        let frame = render(&mut listed, 80, 24, None);
        assert!(
            frame.contains("e edit") && frame.contains("x preview"),
            "{frame}"
        );
        assert!(
            frame.contains("Del delete") && frame.contains("] older"),
            "{frame}"
        );
    }

    #[test]
    fn handoffs_draft_resize_preserves_note_and_confirmation_names_recipient() {
        let task = WorkResult::Tasks {
            items: vec![TaskEntry {
                id: 1,
                revision: 1,
                anchor: Some(test_anchor("from-session")),
                title: "Finish handoff".into(),
                note: String::new(),
                completed: false,
                workspace_directory: Some("/work/payments-web".into()),
            }],
            older: None,
        };
        let mut work = Workbench::new(task, Some(test_anchor("target-session")));
        assert!(matches!(work.key(key(KeyCode::Char('h'))), WorkInput::None));
        assert!(matches!(work.draft, Some(Draft::Handoff { .. })));
        for ch in "Remaining work: run tests".chars() {
            work.key(key(KeyCode::Char(ch)));
        }
        for (width, height) in [(60, 18), (120, 32), (60, 18), (80, 24)] {
            let frame = render(&mut work, width, height, None);
            assert!(
                frame.contains("Remaining work: run tests"),
                "{width}x{height}: {frame}"
            );
            assert!(frame.contains("From "), "{frame}");
            assert!(frame.contains("To "), "{frame}");
        }
        // A literal 'q' edits the note and never quits the editor.
        work.key(key(KeyCode::Char('q')));
        assert!(matches!(work.key(key(KeyCode::Char('q'))), WorkInput::None));
        assert!(matches!(work.draft, Some(Draft::Handoff { .. })));
        work.key(key(KeyCode::Backspace));
        work.key(key(KeyCode::Backspace));
        assert!(matches!(
            work.key(event::KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)),
            WorkInput::Command(WorkCommand::SaveHandoff { id: None, note, .. })
                if note == "Remaining work: run tests"
        ));
        // Empty note save reports the error and stays editable.
        work.draft = Some(Draft::Handoff {
            id: None,
            from: test_anchor("from-session"),
            to: test_anchor("target-session"),
            from_project: Some("payments-web".into()),
            to_project: None,
            note: String::new(),
        });
        assert!(matches!(
            work.key(event::KeyEvent::new(
                KeyCode::Char('s'),
                KeyModifiers::CONTROL
            )),
            WorkInput::None
        ));
        assert_eq!(work.notice, Some("Handoff note required"));
        assert!(matches!(work.draft, Some(Draft::Handoff { .. })));
        let frame = render(&mut work, 80, 24, None);
        assert!(frame.contains("Handoff note required"), "{frame}");
    }

    #[test]
    fn forms_delete_confirmation_names_target_and_requires_explicit_y() {
        let mut work = Workbench::new(tasks(), None);
        assert!(matches!(work.key(key(KeyCode::Delete)), WorkInput::None));
        assert!(matches!(work.draft, Some(Draft::Delete { id: 1, .. })));
        let frame = render(&mut work, 80, 24, None);
        assert!(frame.contains("Delete saved task #1"), "{frame}");
        assert!(frame.contains("Payments API follow-up"), "{frame}");
        assert!(frame.contains("cannot be undone"), "{frame}");
        assert!(
            frame.contains("y delete") && frame.contains("Esc cancel"),
            "{frame}"
        );
        assert!(!frame.contains("Yes"), "no generic confirmation: {frame}");
        for code in [KeyCode::Enter, KeyCode::Char('n'), KeyCode::Char('q')] {
            assert!(matches!(work.key(key(code)), WorkInput::None));
            assert!(matches!(work.draft, Some(Draft::Delete { id: 1, .. })));
        }
        assert!(matches!(
            work.key(key(KeyCode::Char('y'))),
            WorkInput::Command(WorkCommand::DeleteTask(1))
        ));
        // The confirmation stays until the app confirms the result.
        assert!(matches!(work.draft, Some(Draft::Delete { .. })));
        work.apply(tasks());
        assert!(work.draft.is_none());
        work.key(key(KeyCode::Delete));
        assert!(matches!(work.key(key(KeyCode::Esc)), WorkInput::None));
        assert!(work.draft.is_none());
    }

    #[test]
    fn forms_invalid_task_and_decision_inputs_stay_editable_and_report_errors() {
        let mut work = Workbench::new(tasks(), None);
        assert!(matches!(work.key(key(KeyCode::Char('n'))), WorkInput::None));
        let ctrl_s = event::KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL);
        assert!(matches!(work.key(ctrl_s), WorkInput::None));
        assert_eq!(work.notice, Some("Task title required"));
        assert!(matches!(work.draft, Some(Draft::Task { .. })));
        for ch in "New follow-up".chars() {
            work.key(key(KeyCode::Char(ch)));
        }
        assert!(matches!(
            work.key(ctrl_s),
            WorkInput::Command(WorkCommand::SaveTask { title, .. }) if title == "New follow-up"
        ));

        let mut work = Workbench::new(tasks(), None);
        work.apply(WorkResult::TaskDecisions {
            id: 1,
            revision: Some(4),
            items: Vec::new(),
        });
        work.key(key(KeyCode::Char('n')));
        assert!(matches!(work.key(ctrl_s), WorkInput::None));
        assert_eq!(work.notice, Some("Decision text required"));
        assert!(matches!(work.decision_draft, Some(DecisionDraft { .. })));
        let frame = render(&mut work, 80, 24, None);
        assert!(frame.contains("Task decision"), "{frame}");
        assert!(frame.contains("Decision text required"), "{frame}");
        for ch in "Ship with tests".chars() {
            work.key(key(KeyCode::Char(ch)));
        }
        assert!(matches!(
            work.key(ctrl_s),
            WorkInput::Command(WorkCommand::AddTaskDecision { text, .. }) if text == "Ship with tests"
        ));
    }

    #[test]
    fn tasks_list_disambiguates_duplicate_names_and_shows_next_step_without_empty_sections() {
        let items = vec![
            TaskEntry {
                id: 1,
                revision: 1,
                anchor: Some(test_anchor("one")),
                title: "Checkout review".into(),
                note: String::new(),
                completed: false,
                workspace_directory: Some("/work/payments-web".into()),
            },
            TaskEntry {
                id: 2,
                revision: 1,
                anchor: Some(test_anchor("two")),
                title: "Checkout review".into(),
                note: String::new(),
                completed: false,
                workspace_directory: Some("/work/payments-web".into()),
            },
        ];
        let mut work = Workbench::new(
            WorkResult::TaskPage {
                items,
                older: None,
                next_actions: vec![(1, "Finish checklist".into()), (2, "Review diff".into())],
            },
            None,
        );
        let frame = render(&mut work, 120, 32, None);
        assert!(frame.contains("#1") && frame.contains("#2"), "{frame}");
        assert!(frame.contains("Next step"), "{frame}");
        assert!(frame.contains("Finish checklist"), "{frame}");
        assert!(
            !frame.contains("Notes"),
            "empty notes section stays hidden: {frame}"
        );
        work.key(key(KeyCode::Down));
        let frame = render(&mut work, 120, 32, None);
        assert!(frame.contains("Review diff"), "{frame}");
        assert!(!frame.contains("Finish checklist"), "{frame}");
    }

    #[test]
    fn forms_resume_preview_copies_exact_destination_and_never_executes() {
        let request = RequestEntry {
            owner: test_anchor("fixture-session"),
            event_id: "approval-1".into(),
            revision: 2,
            timestamp: 1,
            reason: "approval".into(),
            kind: None,
            command: None,
            seen: false,
            proof: RequestProof {
                snapshot_id: 9.into(),
                history_identity: Some("fixture-history".into()),
            },
        };
        let mut work = Workbench::new(
            WorkResult::Workflow {
                items: vec![request.clone()],
                partial: false,
                deliveries: Vec::new(),
            },
            None,
        );
        let command = work
            .accept_resume(Box::new(crate::WorkflowResume {
                request,
                runtime: crate::ResumeRuntime::Codex,
            }))
            .unwrap();
        assert_eq!(command, "codex resume fixture-session");
        let frame = render(&mut work, 80, 24, None);
        assert!(frame.contains("Native resume command"), "{frame}");
        assert!(frame.contains("codex resume fixture-session"), "{frame}");
        assert!(frame.contains("never executes"), "{frame}");
        assert!(frame.contains("c copy command"), "{frame}");
        assert!(
            matches!(work.key(key(KeyCode::Char('c'))), WorkInput::Copy(text) if text == command)
        );
        assert!(matches!(work.key(key(KeyCode::Char('q'))), WorkInput::None));
        assert!(work.resume_preview.is_some());
        assert!(matches!(work.key(key(KeyCode::Esc)), WorkInput::Back));
        assert!(work.resume_preview.is_none());
    }

    #[test]
    fn workflow_requests_show_age_seen_state_command_and_hide_unsupported_worker_routes() {
        let mut main = RequestEntry {
            owner: test_anchor("main-session"),
            event_id: "approval-main".into(),
            revision: 1,
            timestamp: 1,
            reason: "approval".into(),
            kind: None,
            command: Some("cargo test -p billing".into()),
            seen: false,
            proof: RequestProof {
                snapshot_id: 9.into(),
                history_identity: Some("fixture-history".into()),
            },
        };
        let mut worker = main.clone();
        worker.owner.worker = Some("worker-a".into());
        worker.event_id = "approval-worker".into();
        worker.seen = true;
        main.timestamp = 1;
        let mut work = Workbench::new(
            WorkResult::Workflow {
                items: vec![main, worker],
                partial: false,
                deliveries: Vec::new(),
            },
            None,
        );
        let frame = render(&mut work, 90, 24, None);
        assert!(frame.contains("Workflow requests"), "{frame}");
        assert!(frame.contains("Approval requested"), "{frame}");
        assert!(frame.contains("l locate"), "{frame}");
        assert!(frame.contains("c copy resume"), "{frame}");
        assert!(frame.contains("Recorded command"), "{frame}");
        assert!(frame.contains("cargo test -p billing"), "{frame}");
        assert!(frame.contains("Pending · awaiting a response"), "{frame}");
        work.key(key(KeyCode::Down));
        let frame = render(&mut work, 90, 24, None);
        assert!(frame.contains("Seen locally"), "{frame}");
        assert!(frame.contains("does not resolve"), "{frame}");
        assert!(!frame.contains("l locate"), "{frame}");
        assert!(!frame.contains("c copy resume"), "{frame}");

        let mut empty = Workbench::new(
            WorkResult::Workflow {
                items: Vec::new(),
                partial: false,
                deliveries: Vec::new(),
            },
            None,
        );
        let frame = render(&mut empty, 60, 18, None);
        for kept in ["R refresh", "Tab incidents", "S settings", "Esc back"] {
            assert!(frame.contains(kept), "{kept} missing: {frame}");
        }
        for hidden in [
            "Enter inspect",
            "r seen",
            "l locate",
            "c copy resume",
            "T retry",
        ] {
            assert!(
                !frame.contains(hidden),
                "{hidden} shown without target: {frame}"
            );
        }
    }

    #[test]
    fn reader_prompt_kinds_are_distinct_and_never_reveal_on_selection() {
        use crate::workbench::PromptKind;
        let kinds = [
            PromptKind::User,
            PromptKind::AgentReply,
            PromptKind::Mcp,
            PromptKind::Edit,
            PromptKind::Command,
            PromptKind::Telemetry,
            PromptKind::TelemetryLog,
            PromptKind::Evaluation,
            PromptKind::Investigation,
            PromptKind::LegacyReview,
            PromptKind::LegacyFinding,
        ];
        let titles = kinds.iter().map(|kind| kind.title()).collect::<Vec<_>>();
        for (index, title) in titles.iter().enumerate() {
            assert!(!title.is_empty());
            assert!(
                titles.iter().skip(index + 1).all(|other| other != title),
                "duplicate prompt reader title: {title}"
            );
        }
        let owner = test_anchor("fixture-session");
        let entry = |id: &str| PromptEntry {
            anchor: owner.clone(),
            event_id: id.into(),
            revision: 1,
            timestamp: 1,
            snapshot_id: Some(9.into()),
            history_identity: Some("fixture-history".into()),
        };
        let mut work = Workbench::new(
            WorkResult::Prompts(vec![entry("prompt-1"), entry("prompt-2")]),
            None,
        );
        assert!(matches!(work.key(key(KeyCode::Down)), WorkInput::None));
        assert!(matches!(work.key(key(KeyCode::Up)), WorkInput::None));
        assert!(matches!(
            work.key(key(KeyCode::Enter)),
            WorkInput::Reveal(_)
        ));
        assert!(matches!(work.key(key(KeyCode::Char('c'))), WorkInput::None));
    }

    #[test]
    fn forms_handoff_export_closes_only_on_confirmed_success_and_returns_to_list() {
        let mut work = Workbench::new(
            WorkResult::Handoffs {
                items: vec![HandoffEntry {
                    id: 3,
                    from: test_anchor("source-session"),
                    to: test_anchor("target-session"),
                    from_project: Some("payments-web".into()),
                    to_project: Some("payments-api".into()),
                    note: "Remaining work".into(),
                }],
                older: None,
            },
            None,
        );
        work.apply(WorkResult::HandoffPreview {
            id: 3,
            format: "markdown".into(),
            text: "# Task 3 handoff".into(),
            from: test_anchor("source-session"),
            from_project: Some("payments-web".into()),
            to: test_anchor("target-session"),
            to_project: Some("payments-api".into()),
        });
        work.key(key(KeyCode::Char('x')));
        assert!(work.handoff_export.is_some());
        let destination = std::env::temp_dir().join(format!("ux31g-close-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&destination);
        work.handoff_export.as_mut().unwrap().directory =
            destination.to_string_lossy().into_owned();
        assert!(matches!(
            work.key(key(KeyCode::Enter)),
            WorkInput::Command(WorkCommand::ExportHandoffAs { .. })
        ));
        assert!(
            work.handoff_export.is_some(),
            "submitting keeps the destination form until a result confirms success"
        );
        work.finish_export();
        assert!(work.handoff_export.is_none());
        assert!(work.handoff_preview.is_none());
        let frame = render(
            &mut work,
            80,
            24,
            Some("Saved Markdown and HTML to /tmp/out"),
        );
        assert!(frame.contains("Handoffs"), "{frame}");
        assert!(
            frame.contains("payments-web") && frame.contains("payments-api"),
            "{frame}"
        );
        assert!(
            frame.contains("Saved Markdown and HTML to /tmp/out"),
            "{frame}"
        );
    }
}
