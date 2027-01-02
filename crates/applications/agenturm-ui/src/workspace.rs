//! Session navigation over immutable history pages supplied by the host.

use super::*;
use crate::decision_privacy::PrivacyNotice;
use crate::decision_refresh::{
    DecisionRefreshCoordinator, HomeRefreshMode, RefreshAction, RefreshContext,
};
use crate::keymap::{self, Destination};
use crate::workbench::investigation::{Investigation, InvestigationInput, InvestigationRead};
use crate::workbench::{
    ConversationAccess, ConversationPage, ConversationPart, ConversationPartKind,
    ConversationPartState, PromptKind, PromptReceiver, ReplyEntry, ReplyFinality, WorkInput,
    Workbench, prompt_channel,
};
use agenturm_kernel::session_scope::SessionTimeScope as TimeScope;
use agenturm_kernel::workflow_notifications::WorkflowNotificationAuthority;
use agenturm_kernel::{
    BackfillPhase, BackfillProgress, BackfillState, ObservationKind, ReadSnapshot, RelationshipKind,
};
use ratatui::buffer::CellWidth;
use ratatui::widgets::{Row, Table, TableState};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(super) mod agents_outcome;
mod analytics;
pub(crate) mod assistant_access;
#[cfg(test)]
mod async_input_tests;
#[cfg(test)]
mod attention_ux32_tests;
pub mod changes;
pub(super) mod command_center;
#[cfg(test)]
#[path = "workspace/command_center_visual_tests.rs"]
mod command_center_visual_tests;
#[cfg(test)]
mod conversation_ux33_tests;
mod inspector;
#[cfg(test)]
mod key_contract_ux34_tests;
mod mcp;
pub(super) mod navigation;
mod permissions;
pub(crate) mod prompt;
mod reader;
#[cfg(test)]
mod reader_interaction_tests;
#[cfg(test)]
mod repair739_tests;
pub(crate) mod review_visibility;
#[cfg(test)]
mod reviewed_resurface_tests;
#[cfg(test)]
mod roster_filter_tests;
mod terminal;
mod terminal_signal;
#[cfg(test)]
mod v2_fixture;
#[cfg(test)]
mod v2_g02_tests;
#[cfg(test)]
mod v2_g03_tests;
#[cfg(test)]
mod v2_g06_tests;
#[cfg(test)]
#[path = "workspace/v2_g07_tests.rs"]
mod v2_g07_tests;
mod view_io;

use command_center::{HomeRow, HomeSections};
use prompt::PromptScreen;

/// Presentation and refresh policy for the history opened by the host.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WorkspaceSource {
    #[default]
    Live,
    Archive,
}

fn evidence_inbox_opt_in() -> bool {
    std::env::var_os("AGENTURM_EVIDENCE_INBOX")
        .and_then(|value| value.to_str().map(str::to_owned))
        .is_some_and(|value| matches!(value.as_str(), "1" | "true" | "TRUE" | "yes"))
}

/// Reversible classic-Home preference. The classic Agents view is the default;
/// this explicit switch remains available for compatibility and scripts that
/// force the classic view even when a decision-Home opt-in is present.
fn classic_home_preference() -> bool {
    std::env::var_os("AGENTURM_CLASSIC_HOME")
        .and_then(|value| value.to_str().map(str::to_owned))
        .is_some_and(|value| matches!(value.as_str(), "1" | "true" | "TRUE" | "yes"))
}

/// Explicit opt-in to the experimental decision-first Home. Classic Agents is
/// the default; setting this to a truthy value selects the decision Home unless
/// `AGENTURM_CLASSIC_HOME` explicitly forces classic.
fn decision_home_opt_in() -> bool {
    std::env::var_os("AGENTURM_DECISION_HOME")
        .and_then(|value| value.to_str().map(str::to_owned))
        .is_some_and(|value| matches!(value.as_str(), "1" | "true" | "TRUE" | "yes"))
}

/// Whether this launch opens the decision-first surface.
/// Local native/archive callers pass `opt_in = true`; remote/legacy callers
/// keep it false. The user-facing `AGENTURM_DECISION_HOME=1` switch is required
/// and the classic escape hatch always wins.
pub fn decision_home_enabled(opt_in: bool) -> bool {
    opt_in && decision_home_opt_in() && !classic_home_preference()
}

impl WorkspaceSource {
    fn label(self) -> &'static str {
        match self {
            Self::Live => "Live",
            Self::Archive => "Archive",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecordedSession {
    pub harness_id: String,
    /// Human provider name from the configured source binding, for display only.
    pub provider_display_name: Option<Box<str>>,
    pub session_id: String,
    /// Exact worker identity when the recorded lifecycle names one.
    pub worker_id: Option<String>,
    pub task_title: Option<Box<str>>,
    pub native_context: Option<Box<NativeSessionContext>>,
    /// Operator-linked project or the exact native session’s recorded workspace.
    pub project_path: Option<Box<str>>,
    pub project_origin: Option<ProjectOrigin>,
    pub updated_at_unix_ns: u64,
    pub snapshot_id: ReadSnapshot,
    pub state: Option<String>,
    pub reason: Option<String>,
    pub turn_id: Option<String>,
    /// Bounded child lifecycle evidence; never folded into the parent state.
    pub worker_failures: Vec<WorkerOutcome>,
    pub worker_failures_truncated: bool,
    pub parent_session_id: Option<String>,
    pub relationship_kind: Option<RelationshipKind>,
    pub review_version: ReviewVersion,
    pub reviewed: bool,
    pub review_status_known: bool,
    pub pending_status_known: bool,
    pub history_identity: Option<String>,
    pub pending_requests: Vec<RequestEntry>,
    /// Proof-scoped attention facts, supplied independently of title enrichment.
    pub home_evidence: HomeEvidence,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkerOutcome {
    pub worker_id: String,
    pub turn_id: Option<String>,
    pub state: String,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HomeEvidence {
    pub review: Option<Box<HomeReview>>,
    pub working_at_unix_ns: Option<u64>,
    /// Display-safe observed outcome facts produced by provider-neutral evidence
    /// projection for the shared Agents/Review outcome contract.
    pub observed: Option<Box<crate::outcome::ObservedOutcome>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HomeReview {
    pub turn: RecordedTurn,
    pub changed_at_unix_ns: u64,
    pub summary: Option<Box<str>>,
}

/// Explicit display metadata, separate from stable source/session identity.
impl RecordedSession {
    /// Human-readable primary label; stable identity stays in details and links.
    pub fn display_name(&self) -> std::borrow::Cow<'_, str> {
        command_center::name(self)
    }

    /// Human provider label from registration or the legacy presentation aliases.
    /// Never use it to select a source or authorize a handoff.
    pub fn provider_label(&self) -> &str {
        command_center::provider(self)
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct NativeSessionContext {
    pub recent_permission: Option<Box<str>>,
    pub agent_name: Option<Box<str>>,
    pub agent_role: Option<Box<str>>,
    pub agent_path: Option<Box<str>>,
    pub model_provider: Option<Box<str>>,
    pub last_activity: Option<Box<str>>,
}

/// Authority for a public project heading; never inferred from captured text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProjectOrigin {
    OperatorTaskWorkspace,
    NativeRecordedWorkspace,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReviewVersion {
    pub receipt_sequence: u64,
    pub retained_observations: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionCursor {
    pub harness_id: String,
    pub session_id: String,
    pub updated_at_unix_ns: u64,
    pub snapshot_id: ReadSnapshot,
}

/// Opaque host resume point for the open-request page, not the roster cursor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RequestContinuation {
    pub proof: RequestProof,
    pub token: String,
}

#[derive(Clone)]
pub struct SessionCatalog {
    pub sessions: Vec<RecordedSession>,
    /// Opaque proof of the local file that supplied the page. Other readers
    /// bind the selection with their history identity or read incarnation.
    pub local_history_file: Option<LocalHistoryFile>,
    pub older: Option<SessionCursor>,
    pub request_continuation: Option<RequestContinuation>,
    pub notice: Option<String>,
    /// Host-local calendar date at the page read, [midnight, next midnight) in Unix ns.
    pub local_day: std::ops::Range<u64>,
}

#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant)] // Keep the public recorded-session selection inline.
pub enum HistorySelection {
    All(WorkspaceView),
    Session(RecordedSession, SessionView),
    ReviewEdits(Box<RecordedSession>),
    Turn(RecordedTurn),
    /// A Review route pinned to one exact recorded turn and worker.
    TurnReview(Box<RecordedTurn>),
    PermissionTimeline(Box<PermissionRoute>),
    PermissionEvent(Box<PermissionEventRef>),
    McpSearch {
        scope: McpSearchScope,
        query: String,
        snapshot_id: ReadSnapshot,
    },
    McpTraces {
        source_id: ExtensionId,
        event_id: String,
        revision: u32,
        snapshot_id: ReadSnapshot,
    },
}

#[derive(Clone, Debug)]
pub enum McpSearchScope {
    All,
    Session(Box<RecordedSession>),
    Turn(Box<RecordedTurn>),
}

impl McpSearchScope {
    fn anchor(&self) -> Option<WorkAnchor> {
        match self {
            Self::All => None,
            Self::Session(row) => Some(WorkAnchor::from(row.as_ref())),
            Self::Turn(row) => Some(WorkAnchor {
                source: row.harness_id.clone(),
                session: row.session_id.clone(),
                worker: row.worker_id.clone(),
                turn: Some(row.turn_id.clone()),
            }),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionView {
    Overview,
    Details,
    Activity,
    Mcp,
    Tools,
    Review,
    Permissions,
    Metrics,
    Usage,
    Traces,
    Changes,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkspaceView {
    Overview,
    Activity,
    Mcp,
    Operations,
    Findings,
    Host,
    Metrics,
    Usage,
    Traces,
}

fn time_label(scope: TimeScope) -> &'static str {
    match scope {
        TimeScope::Today => "Today",
        TimeScope::History => "History",
    }
}

pub enum WorkspaceRequest {
    Sessions(Option<SessionCursor>),
    SessionsIfChanged,
    MoreRequests(RequestContinuation),
    MarkReviewed(RecordedSession),
    Work(WorkCommand),
    MetricHistory(Box<agenturm_kernel::retained_history::MetricHistoryQuery>),
    ReviewVisibility(bool),
    EvidenceInbox,
    DecisionHome {
        saved: bool,
        selected: Option<evidence_inbox::InboxOwnerKey>,
        filter: evidence_inbox::InboxFilter,
    },
    DecisionVisitAck {
        saved: bool,
        request: Box<decision_visits::VisitActionRequest>,
    },
    DecisionVisitUndo {
        saved: bool,
        request: Box<decision_visits::VisitUndoRequest>,
    },
    History {
        selection: HistorySelection,
        before: Option<ObservationPosition>,
        include_reviews: bool,
    },
}

#[allow(clippy::large_enum_variant)] // History pages stay inline with their typed Overview action.
pub enum WorkspaceResponse {
    Sessions(SessionCatalog),
    SessionsUnchanged,
    MoreRequests {
        from: RequestContinuation,
        rows: Vec<RecordedSession>,
        next: Option<RequestContinuation>,
        partial: bool,
    },
    ReviewSaved,
    Work(WorkResult),
    MetricHistory(agenturm_kernel::retained_history::MetricHistoryPage),
    ReviewVisibility(bool),
    EvidenceInbox(Box<evidence_inbox::InboxState>),
    DecisionHome(Box<DecisionHomePage>),
    DecisionVisitState(Box<decision_visits::VisitState>),
    History(HistoryPage),
}

/// Typed Home page projection returned by the app's off-thread reader. All
/// fields are safe for presentation; exact identities stay in typed state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionHomePage {
    pub input: evidence_inbox::decision_home::DecisionHomeInput,
    pub selected_owner: Option<evidence_inbox::InboxOwnerKey>,
    pub health: Option<decision_health::DecisionHealthState>,
    pub visits: Option<decision_visits::VisitState>,
    pub reviews: std::collections::BTreeMap<
        agenturm_kernel::exception_candidates::ExceptionCandidateId,
        evidence_inbox::decision_review::DecisionReviewInput,
    >,
    pub notice: Option<String>,
    pub sessions_loaded: usize,
    pub source_failed: bool,
    pub saved: bool,
    /// True for the bounded first-paint projection; false for complete evidence.
    pub progressive: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Filter {
    #[default]
    All,
    Attention,
    Active,
    Finished,
    Inactive,
    ToReview,
}

impl Filter {
    /// Full legacy inventory retained for the older filter-count projection.
    const ORDER: [Self; 6] = [
        Self::All,
        Self::Attention,
        Self::Active,
        Self::Finished,
        Self::Inactive,
        Self::ToReview,
    ];

    /// The outcome-first Agents screen exposes four condition filters.
    pub(super) const PRIMARY: [Self; 4] =
        [Self::All, Self::Attention, Self::Active, Self::Finished];

    fn next(self) -> Self {
        Self::PRIMARY[(self as usize + 1) % Self::PRIMARY.len()]
    }

    fn previous(self) -> Self {
        Self::PRIMARY[(self as usize + Self::PRIMARY.len() - 1) % Self::PRIMARY.len()]
    }

    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Active => "Working",
            Self::Attention => "Needs attention",
            Self::Finished => "Completed",
            Self::Inactive => "Inactive",
            Self::ToReview => "To review",
        }
    }

    fn accepts(self, session: &RecordedSession) -> bool {
        let state = session.state.as_deref();
        match self {
            Self::All => true,
            Self::Attention => crate::outcome::agent_outcome(session).is_attention(),
            Self::Active => {
                let outcome = crate::outcome::agent_outcome(session);
                let lifecycle = crate::lifecycle::assess_session(session);
                session.pending_status_known
                    && !command_center::stale_working(session)
                    && lifecycle.state == crate::lifecycle::LifecycleState::Working
                    && outcome.is_working()
            }
            Self::Finished => {
                let outcome = crate::outcome::agent_outcome(session);
                let lifecycle = crate::lifecycle::assess_session(session);
                session.pending_status_known
                    && lifecycle.state != crate::lifecycle::LifecycleState::Working
                    && outcome.is_completed()
            }
            Self::Inactive => {
                session.pending_status_known
                    && matches!(
                        state,
                        Some("paused" | "idle" | "stopped" | "cancelled" | "canceled" | "closed")
                    )
            }
            Self::ToReview => crate::reviewed::needs_review(session),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct AgentRow {
    index: usize,
    depth: usize,
    has_children: bool,
    #[allow(dead_code)]
    status_rank: u8,
}

#[derive(Default)]
struct AgentList {
    catalog: Option<SessionCatalog>,
    visible: Vec<AgentRow>,
    selection: TableState,
    filter: Filter,
    grouping: command_center::Grouping,
    search: String,
    editing: bool,
    flat: bool,
    help: bool,
    show_more_selected: bool,
    display_offset: usize,
    wheel_scrolling: bool,
    catalog_labels: command_center::CatalogLabels,
    roster: command_center::Roster,
    /// Outcome contract rows aligned with the current catalog's sessions.
    outcome_rows: Vec<crate::outcome::AgentOutcome>,
    /// Section counts for the loaded page after search/scope/time filters.
    outcome_counts: crate::outcome::OutcomeCounts,
    home_sections: HomeSections,
    home_revision: u64,
    paused: bool,
    collapsed: BTreeSet<(String, String)>,
    time_scope: TimeScope,
    session_scope: Option<(String, String)>,
    failed_runs_only: bool,
    /// Include confirmed delegated descendants of `session_scope`.
    subtree_scope: bool,
    scope_members: Option<BTreeSet<(String, String)>>,
    subtree_unsupported: usize,
    subtree_outside_page: usize,
    lost_selection: bool,
}

// The locator revalidates the request and process identity on demand. The
// roster never probes /proc or claims to know a pane from metadata alone.
fn locatable_request(session: &RecordedSession) -> Option<&RequestEntry> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    session
        .pending_requests
        .iter()
        .filter(|request| {
            let owner = &request.owner;
            owner.worker.is_none()
                && match owner
                    .source
                    .strip_prefix("harness.")
                    .and_then(|s| s.split('.').next())
                {
                    Some("codex" | "claude") => true,
                    Some("kiro") => owner.session.starts_with("sess_"),
                    _ => false,
                }
        })
        .max_by_key(|request| request.timestamp)
}

impl AgentList {
    fn current(&self) -> Option<&RecordedSession> {
        if self.show_more_selected {
            return None;
        }
        let position = self.visible.get(self.selection.selected()?)?.index;
        self.catalog.as_ref()?.sessions.get(position)
    }

    /// Semantic top-row anchor: exact task identity plus its offset from the
    /// first displayed task (0 when the top row is the task itself, 1 when a
    /// preceding group heading is visible).
    fn roster_scroll_anchor(&self) -> Option<RosterScrollAnchor> {
        let catalog = self.catalog.as_ref()?;
        let rows = &self.roster.rows;
        if rows.is_empty() {
            return None;
        }
        let offset = self.display_offset.min(rows.len().saturating_sub(1));
        let (row_index, task_position) =
            rows.iter()
                .enumerate()
                .skip(offset)
                .find_map(|(row, display)| match display {
                    command_center::DisplayRow::Task { position, .. } => Some((row, *position)),
                    _ => None,
                })?;
        let task = self.visible.get(task_position)?;
        let session = catalog.sessions.get(task.index)?;
        Some((scroll_identity(session), row_index.saturating_sub(offset)))
    }

    fn resolve_roster_scroll_anchor(&self, anchor: &RosterScrollAnchor) -> Option<usize> {
        let catalog = self.catalog.as_ref()?;
        let position = self.visible.iter().position(|task| {
            catalog
                .sessions
                .get(task.index)
                .is_some_and(|session| scroll_identity(session) == anchor.0)
        })?;
        let row = *self.roster.task_rows.get(position)?;
        let rows = self.roster.rows.len().saturating_sub(1);
        Some(row.saturating_sub(anchor.1).min(rows))
    }

    /// Returns true when a prior identity disappeared from the new page.
    fn update(&mut self, catalog: SessionCatalog) -> bool {
        let scroll_anchor = self.roster_scroll_anchor();
        let identity = self
            .current()
            .map(crate::outcome::OutcomeIdentity::from_session);
        self.catalog_labels.update(&catalog.sessions);
        self.home_sections = HomeSections::from_catalog(Some(&catalog));
        self.home_revision = self.home_revision.wrapping_add(1);
        self.catalog = Some(catalog);
        self.apply_filters_identity(identity.as_ref());
        if let Some(offset) = scroll_anchor
            .as_ref()
            .and_then(|anchor| self.resolve_roster_scroll_anchor(anchor))
        {
            self.display_offset = offset;
        }
        self.lost_selection
    }

    /// Match the ordered basic page. Pinned attention sessions may follow
    /// that prefix, but must share its snapshot and leave pagination intact.
    fn matches_base(current: &SessionCatalog, incoming: &SessionCatalog, len: usize) -> bool {
        let Some(snapshot) = current.sessions.first().map(|row| row.snapshot_id) else {
            return false;
        };
        current.local_history_file == incoming.local_history_file
            && current.older == incoming.older
            && current.sessions.len() >= len
            && incoming.sessions.len() >= len
            && current
                .sessions
                .iter()
                .all(|row| row.snapshot_id == snapshot)
            && incoming
                .sessions
                .iter()
                .all(|row| row.snapshot_id == snapshot)
            && current
                .sessions
                .iter()
                .zip(&incoming.sessions)
                .take(len)
                .all(|(a, b)| {
                    a.harness_id == b.harness_id
                        && a.session_id == b.session_id
                        && a.worker_id == b.worker_id
                        && a.history_identity == b.history_identity
                        && a.review_version == b.review_version
                })
    }

    fn enrich(&mut self, mut catalog: SessionCatalog, base_len: usize) -> bool {
        let Some(page) = self.catalog.as_ref() else {
            return false;
        };
        if !Self::matches_base(page, &catalog, base_len) {
            return false;
        }
        // A local MarkReviewed can complete while metadata is being read.
        // Preserve it only for the exact source/session/worker/turn and
        // evidence receipt; a newer revision or other identity must not be
        // acknowledged by an older local acknowledgement.
        let reviewed: Vec<RecordedSession> = page
            .sessions
            .iter()
            .filter(|row| row.reviewed)
            .cloned()
            .collect();
        for enriched in &mut catalog.sessions {
            if reviewed
                .iter()
                .any(|prior| crate::reviewed::same_review_target(prior, enriched))
            {
                enriched.reviewed = true;
                enriched.review_status_known = true;
            }
        }
        let show_more = self.show_more_selected;
        self.update(catalog);
        self.show_more_selected = show_more
            && !self.visible.is_empty()
            && self.catalog.as_ref().is_some_and(|c| c.older.is_some());
        true
    }

    /// Exact-agent or evidence-backed subtree membership, without time scope.
    fn in_identity_scope(&self, session: &RecordedSession) -> bool {
        match &self.session_scope {
            None => true,
            Some(_) => self
                .scope_members
                .as_ref()
                .is_some_and(|members| members.contains(&session_key(session))),
        }
    }

    fn matches_search(&self, row: &RecordedSession, query: &str) -> bool {
        if query.is_empty() {
            return true;
        }
        let matches = |text: &str| text.to_lowercase().contains(query);
        let context = row.native_context.as_deref();
        [
            Some(row.session_id.as_str()),
            Some(row.harness_id.as_str()),
            row.worker_id.as_deref(),
            row.task_title.as_deref(),
            row.project_path.as_deref(),
            row.state.as_deref(),
            row.reason.as_deref(),
            context.and_then(|c| c.agent_name.as_deref()),
            context.and_then(|c| c.agent_role.as_deref()),
            context.and_then(|c| c.agent_path.as_deref()),
            context.and_then(|c| c.model_provider.as_deref()),
            Some(row.provider_label()),
            command_center::status(row).label(),
        ]
        .into_iter()
        .flatten()
        .any(matches)
            || matches(&self.catalog_labels.session_name(row))
            || command_center::roster_activity(row)
                .is_some_and(|action| matches(action) || matches(&format!("Last: {action}")))
            || {
                let outcome = crate::outcome::agent_outcome(row);
                matches(&outcome.title)
                    || matches(&outcome.status_label)
                    || matches(&outcome.detail)
                    || outcome.attention_reason.as_deref().is_some_and(matches)
                    || outcome.observed.lines().iter().any(|line| matches(line))
            }
    }

    /// Recomputes the exact-agent or evidence-backed subtree membership once
    /// per filter pass. Unsupported and off-page relationships stay counted so
    /// the footer can disclose them instead of silently widening the scope.
    fn refresh_scope_members(&mut self) {
        let Some(root) = self.session_scope.clone() else {
            self.scope_members = None;
            self.subtree_unsupported = 0;
            self.subtree_outside_page = 0;
            return;
        };
        let Some(catalog) = &self.catalog else {
            self.scope_members = Some(BTreeSet::from([root]));
            self.subtree_unsupported = 0;
            self.subtree_outside_page = 0;
            return;
        };
        let (members, unsupported, outside) =
            scope_members(&catalog.sessions, &root, self.subtree_scope);
        self.scope_members = Some(members);
        self.subtree_unsupported = unsupported;
        self.subtree_outside_page = outside;
    }

    fn apply_filters(&mut self, identity: Option<&(String, String)>) {
        let identity = identity.map(|(source, session)| {
            if let Some(current) = self.current()
                && current.harness_id == *source
                && current.session_id == *session
            {
                return crate::outcome::OutcomeIdentity::from_session(current);
            }
            let worker_id = self.catalog.as_ref().and_then(|catalog| {
                catalog
                    .sessions
                    .iter()
                    .find(|row| row.harness_id == *source && row.session_id == *session)
                    .and_then(|row| row.worker_id.clone())
            });
            crate::outcome::OutcomeIdentity {
                source_id: source.clone(),
                session_id: session.clone(),
                worker_id,
            }
        });
        self.apply_filters_identity(identity.as_ref());
    }

    fn apply_filters_identity(&mut self, identity: Option<&crate::outcome::OutcomeIdentity>) {
        self.wheel_scrolling = false;
        self.refresh_scope_members();
        agents_outcome::rebuild(self, identity);
    }

    fn toggle_tree(&mut self) {
        let identity = self.current().map(session_key);
        self.flat = !self.flat;
        self.apply_filters(identity.as_ref());
    }

    fn expand(&mut self, expand: bool) {
        if let Some(row) = self
            .selection
            .selected()
            .and_then(|index| self.visible.get(index))
            && row.has_children
            && let Some(identity) = self.current().map(session_key)
        {
            if expand {
                self.collapsed.remove(&identity);
            } else {
                if self.collapsed.len() >= 200 {
                    self.collapsed.pop_first();
                }
                self.collapsed.insert(identity.clone());
            }
            self.apply_filters(Some(&identity));
        }
    }

    fn inspect_relative(&mut self, direction: KeyCode) {
        if direction == KeyCode::Down || direction == KeyCode::Right {
            self.expand(true);
        }
        let Some(index) = self.selection.selected() else {
            return;
        };
        let Some(current) = self.current() else {
            return;
        };
        let sessions = &self
            .catalog
            .as_ref()
            .expect("selected session has catalog")
            .sessions;
        let next = match direction {
            KeyCode::Up => current.parent_session_id.as_deref().and_then(|parent| {
                self.visible.iter().position(|row| {
                    let candidate = &sessions[row.index];
                    candidate.harness_id == current.harness_id && candidate.session_id == parent
                })
            }),
            KeyCode::Down => self.visible.iter().position(|row| {
                let candidate = &sessions[row.index];
                candidate.harness_id == current.harness_id
                    && candidate.parent_session_id.as_deref() == Some(&current.session_id)
            }),
            KeyCode::Right if !self.flat => {
                let depth = self.visible[index].depth;
                self.visible
                    .iter()
                    .enumerate()
                    .skip(index + 1)
                    .take_while(|(_, row)| row.depth > depth)
                    .find_map(|(position, row)| {
                        Filter::Attention
                            .accepts(&sessions[row.index])
                            .then_some(position)
                    })
            }
            _ => None,
        };
        if let Some(next) = next {
            self.selection.select(Some(next));
        }
    }

    fn scroll_roster(&mut self, down: bool, capacity: u16) -> bool {
        let offset = if down {
            (self.display_offset + 3).min(agents_outcome::last_offset(self, capacity))
        } else {
            self.display_offset.saturating_sub(3)
        };
        if self.display_offset == offset {
            return false;
        }
        self.wheel_scrolling = true;
        self.display_offset = offset;
        true
    }

    fn move_selection(&mut self, down: bool) {
        if self.show_more_selected {
            if !down {
                self.show_more_selected = false;
            }
            return;
        }
        if down
            && self
                .selection
                .selected()
                .is_some_and(|i| i + 1 == self.visible.len())
            && self
                .catalog
                .as_ref()
                .is_some_and(|catalog| catalog.older.is_some())
        {
            self.show_more_selected = true;
            return;
        }
        if let Some(index) = self.selection.selected() {
            let next = if down {
                (index + 1).min(self.visible.len().saturating_sub(1))
            } else {
                index.saturating_sub(1)
            };
            self.selection.select(Some(next));
        }
    }
}

#[allow(dead_code)]
fn session_status_rank(row: &RecordedSession) -> u8 {
    if Filter::Active.accepts(row) {
        4
    } else if !row.pending_requests.is_empty() {
        3
    } else if Filter::Finished.accepts(row) {
        2
    } else if matches!(
        row.state.as_deref(),
        Some("waiting" | "blocked" | "interrupted" | "failed")
    ) {
        1
    } else {
        0
    }
}

// Palette keys are searchable but are not used as row labels or details.
fn session_choice_key(row: &RecordedSession) -> String {
    let mut key = format!("session|{}|{}", row.harness_id, row.session_id);
    if let Some(worker) = &row.worker_id {
        key.push('|');
        key.push_str(worker);
    }
    key
}

/// Chooser row: readable owner, project, time, and collision-only runtime or
/// worker markers. Raw source/session/worker identifiers never appear here.
fn session_choice_label(
    labels: &command_center::CatalogLabels,
    row: &RecordedSession,
    collision: bool,
    ordinal: Option<usize>,
) -> String {
    let name = visible_text(labels.session_name(row).trim());
    let mut parts = vec![if name.is_empty() {
        "Session".into()
    } else {
        name
    }];
    let project = row.project_origin.and_then(|_| {
        labels
            .project_name(row)
            .map(str::to_owned)
            .or_else(|| Some(command_center::project(row).to_owned()))
    });
    if let Some(project) = project {
        let project = visible_text(&project);
        if !parts.iter().any(|part| part.contains(&project)) {
            parts.push(project);
        }
    }
    if row.updated_at_unix_ns != 0 {
        let age = age(row.updated_at_unix_ns);
        if age != "—" {
            parts.push(age);
        }
    }
    if collision {
        let provider = visible_text(command_center::provider(row));
        if !parts.iter().any(|part| part == &provider) {
            parts.push(provider);
        }
        if row.worker_id.is_some() {
            parts.push("worker".into());
        }
        if row.updated_at_unix_ns != 0 {
            let clock = crate::time_format::clock(row.updated_at_unix_ns);
            let clock = clock.get(..5).unwrap_or(clock.as_str());
            parts.push(format!("updated {clock}"));
        }
        if let Some(ordinal) = ordinal {
            parts.push(format!("run {ordinal}"));
        }
    }
    parts.join(" · ")
}

fn session_choice_detail(labels: &command_center::CatalogLabels, row: &RecordedSession) -> String {
    let _ = labels;
    let mut parts = vec![visible_text(command_center::provider(row))];
    if row.project_origin.is_some() {
        parts.push(visible_text(command_center::project(row)));
    }
    if let Some(state) = row
        .state
        .as_deref()
        .map(str::trim)
        .filter(|state| !state.is_empty())
    {
        parts.push(visible_text(state));
    }
    if row.worker_id.is_some() {
        parts.push("worker".into());
    }
    if row.updated_at_unix_ns != 0 {
        parts.push(format!(
            "updated {}",
            crate::time_format::timestamp(row.updated_at_unix_ns)
        ));
    }
    parts.join(" · ")
}

// Reader failures can contain backend diagnostics instead of presentation
// text. Keep those diagnostics out of ordinary status messages; never apply
// this check to prompts, paths, commands or other authored evidence.
fn has_opaque_reference(text: &str) -> bool {
    text.split(|ch: char| !ch.is_ascii_hexdigit() && ch != '-')
        .any(|token| {
            let hex = token.bytes().filter(u8::is_ascii_hexdigit).count();
            (hex >= 32 && hex == token.len())
                || (hex == 32
                    && token.len() == 36
                    && [8, 13, 18, 23].iter().all(|&i| token.as_bytes()[i] == b'-'))
        })
}

fn public_diagnostic(reason: String, fallback: &str) -> String {
    if has_opaque_reference(&reason) {
        fallback.into()
    } else {
        reason
    }
}

fn session_key(row: &RecordedSession) -> (String, String) {
    (row.harness_id.clone(), row.session_id.clone())
}

type RosterScrollAnchor = ((String, String, Option<String>), usize);

/// Row identity for scroll anchoring, including the exact worker when present.
fn scroll_identity(row: &RecordedSession) -> (String, String, Option<String>) {
    (
        row.harness_id.clone(),
        row.session_id.clone(),
        row.worker_id.clone(),
    )
}

/// Roster facet over recorded lifecycle and worker failures.
fn failed_or_interrupted_run(row: &RecordedSession) -> bool {
    !row.worker_failures.is_empty()
        || matches!(row.state.as_deref(), Some("failed" | "interrupted"))
}

/// Exact-agent membership or an evidence-backed delegated subtree.
///
/// Only a `delegated` relationship with a parent retained on this page joins
/// the subtree. `forked`, cross-family and off-page parents are counted, not
/// guessed. This keeps the scope honest: an unsupported relationship never
/// silently becomes a descendant, and a recorded lifecycle never proves a live
/// process.
fn scope_members(
    sessions: &[RecordedSession],
    root: &(String, String),
    subtree: bool,
) -> (BTreeSet<(String, String)>, usize, usize) {
    let mut members = BTreeSet::from([root.clone()]);
    if !subtree {
        return (members, 0, 0);
    }
    let identities = family_owners(sessions);
    let family = source_family(&root.0);
    let mut unsupported = 0;
    let mut outside = 0;
    // A cached root from another page is not evidence that this page's child belongs to it.
    let mut frontier = sessions
        .iter()
        .position(|r| r.harness_id == root.0 && r.session_id == root.1)
        .into_iter()
        .collect::<Vec<_>>();
    while let Some(parent) = frontier.pop() {
        for (child, row) in sessions.iter().enumerate() {
            let parent_id = sessions[parent].session_id.as_str();
            if row.parent_session_id.as_deref() != Some(parent_id) {
                continue;
            }
            if row.relationship_kind != Some(RelationshipKind::Delegated)
                || identities.get(&(source_family(&row.harness_id), parent_id))
                    != Some(&Some(parent))
            {
                unsupported += 1;
                continue;
            }
            if members.insert(session_key(row)) {
                frontier.push(child);
            }
        }
    }
    // A delegated row whose parent is not retained on this page cannot be
    // attributed to any root on this page. Report the coverage gap rather than
    // attaching it to the nearest relationship.
    for row in sessions {
        if row.relationship_kind == Some(RelationshipKind::Delegated)
            && source_family(&row.harness_id) == family
            && let Some(parent) = row.parent_session_id.as_deref()
            && !identities.contains_key(&(family, parent))
        {
            outside += 1;
        }
    }
    (members, unsupported, outside)
}

fn source_family(source: &str) -> &str {
    // Generated per-file discovery IDs use a 32-character path digest.
    // Explicit source IDs retain their complete namespace.
    if let Some((family, suffix)) = source.rsplit_once('.')
        && family.starts_with("harness.")
        && suffix.len() == 32
        && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return family;
    }
    source
}

/// A delegated edge records a native parent, not its discovery-file digest.
fn family_owners(sessions: &[RecordedSession]) -> HashMap<(&str, &str), Option<usize>> {
    let mut identities = HashMap::new();
    for (index, row) in sessions.iter().enumerate() {
        let key = (source_family(&row.harness_id), row.session_id.as_str());
        identities
            .entry(key)
            .and_modify(|id| *id = None)
            .or_insert(Some(index));
    }
    identities
}

#[allow(dead_code)]
fn agent_rows(
    sessions: &[RecordedSession],
    matching: &[usize],
    flat: bool,
    collapsed: &BTreeSet<(String, String)>,
) -> Vec<AgentRow> {
    let mut rows = Vec::with_capacity(matching.len());
    if flat {
        rows.extend(matching.iter().map(|&index| AgentRow {
            index,
            depth: 0,
            has_children: false,
            status_rank: session_status_rank(&sessions[index]),
        }));
        return rows;
    }
    let identities = family_owners(sessions);
    let selected = matching.iter().copied().collect::<BTreeSet<_>>();
    let mut parents = vec![None; sessions.len()];
    let mut children = vec![Vec::new(); sessions.len()];
    for &index in matching {
        let row = &sessions[index];
        if row.relationship_kind == Some(RelationshipKind::Delegated)
            && let Some(parent) = row.parent_session_id.as_deref()
            && let Some(Some(parent)) = identities.get(&(source_family(&row.harness_id), parent))
            && *parent != index
            && selected.contains(parent)
        {
            parents[index] = Some(*parent);
            children[*parent].push(index);
        }
    }
    // Treat a cycle and its connected descendants as separate rows. There is
    // no verified root for that projection.
    let mut seen = vec![false; sessions.len()];
    let mut stack = Vec::new();
    for &root in matching.iter().filter(|&&id| parents[id].is_none()) {
        stack.push((root, 0usize, true));
        while let Some((index, depth, show)) = stack.pop() {
            if std::mem::replace(&mut seen[index], true) {
                continue;
            }
            let has_children = !children[index].is_empty();
            if show {
                rows.push(AgentRow {
                    index,
                    depth,
                    has_children,
                    status_rank: session_status_rank(&sessions[index]),
                });
            }
            let show_children =
                show && (!has_children || !collapsed.contains(&session_key(&sessions[index])));
            stack.extend(
                children[index]
                    .iter()
                    .rev()
                    .map(|&child| (child, depth + 1, show_children)),
            );
        }
    }
    rows.extend(
        matching
            .iter()
            .filter(|&&id| !seen[id])
            .map(|&index| AgentRow {
                index,
                depth: 0,
                has_children: false,
                status_rank: session_status_rank(&sessions[index]),
            }),
    );
    rows
}

pub(super) fn move_selection(selection: &mut ListState, count: usize, down: bool) {
    if count != 0 {
        let current = selection.selected().unwrap_or_default();
        let next = if down {
            (current + 1).min(count - 1)
        } else {
            current.saturating_sub(1)
        };
        selection.select(Some(next));
    }
}

fn plain_key(ch: char) -> event::KeyEvent {
    event::KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)
}

fn plain_code(code: KeyCode) -> event::KeyEvent {
    event::KeyEvent::new(code, KeyModifiers::NONE)
}

const CACHE_LIMIT: usize = 4;
const REFRESH_INTERVAL: Duration = Duration::from_secs(3);
const CONVERSATION_REFRESH_INTERVAL: Duration = Duration::from_millis(500);
const CONVERSATION_RETRY_INTERVAL: Duration = Duration::from_secs(1);
/// Mirrors `content_preview::CONVERSATION_REFRESH_REQUIRED` in agenturm-app.
const CONVERSATION_REFRESH_REQUIRED: &str =
    "The selected conversation changed since this page loaded";
const LEGACY_CONVERSATION_SNAPSHOT_STALE: &str = "The selected conversation snapshot changed";
/// A durable change is coalesced until the active roster can read it.
#[derive(Default)]
pub struct RosterWakeSignal(Mutex<Option<Instant>>);

impl RosterWakeSignal {
    pub fn raise(&self) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_or_insert_with(Instant::now);
    }

    fn take(&self) -> Option<Instant> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }
}

const INITIAL_EMPTY_SESSIONS_RETRY: Duration = Duration::from_millis(1200);

#[derive(Default)]
struct InitialSessionsRefresh {
    response_received: bool,
}

impl InitialSessionsRefresh {
    fn interval_after_response(&mut self, sessions_empty: bool) -> Duration {
        if !self.response_received {
            self.response_received = true;
            if sessions_empty {
                return INITIAL_EMPTY_SESSIONS_RETRY;
            }
        }
        REFRESH_INTERVAL
    }
}

/// Deterministic Review control order for Tab / Shift+Tab and Enter/Space.
const REVIEW_CONTROLS: &[(&str, char)] = &[
    ("Earlier", ']'),
    ("Refresh", 'R'),
    ("Copy", 'c'),
    ("Export", 'x'),
    ("Save task", 's'),
    ("Excerpt", 'o'),
    ("Draft", 'd'),
    ("Back", '\u{0}'),
];

struct HistoryView {
    selection: HistorySelection,
    page: PageView,
    lifecycle_events: Vec<(u64, String)>,
    tool_started_at: Vec<u64>,
    newer: VecDeque<PageView>,
    analytics: Option<analytics::HistoryAnalytics>,
    permissions: Option<permissions::Browser>,
    show_evidence: bool,
}

impl HistoryView {
    fn new(selection: HistorySelection, mut page: HistoryPage) -> Self {
        let mut lifecycle_events = Vec::new();
        let mut tool_started_at = Vec::new();
        for observation in &page.snapshot.observations {
            match &observation.kind {
                ObservationKind::Lifecycle { state, .. } => {
                    lifecycle_events.push((observation.observed_at_unix_ns, state.clone()))
                }
                ObservationKind::Tool { result, .. } if result == "started" => {
                    tool_started_at.push(observation.observed_at_unix_ns);
                }
                _ => {}
            }
        }
        let analytics = analytics::HistoryAnalytics::take(&selection, &mut page);
        let permissions = page
            .features
            .permission_timeline
            .take()
            .map(|page| permissions::Browser::new(*page));
        let mut page = Self::make_page(&selection, page);
        if matches!(
            selection,
            HistorySelection::All(WorkspaceView::Metrics)
                | HistorySelection::Session(_, SessionView::Metrics)
        ) {
            page.ui.select_metrics();
        }
        if let HistorySelection::McpSearch { query, .. } = &selection {
            page.operation_table.show_retained_search(query);
        }
        Self {
            selection,
            page,
            lifecycle_events,
            tool_started_at,
            newer: VecDeque::new(),
            analytics,
            permissions,
            show_evidence: false,
        }
    }

    fn make_page(selection: &HistorySelection, page: HistoryPage) -> PageView {
        let mut page = PageView::new(page, matches!(selection, HistorySelection::Turn(_)));
        if matches!(
            selection,
            HistorySelection::Session(_, SessionView::Activity)
                | HistorySelection::All(WorkspaceView::Activity)
        ) {
            page.ui.select_latest_action();
        }
        if matches!(selection, HistorySelection::ReviewEdits(_)) {
            let selected = (!page.operation_details.is_empty()).then_some(0);
            page.operation_picker = Some((
                OperationDetailKind::Edit,
                ListState::default().with_selected(selected),
            ));
        }
        page
    }

    fn active_analytics(&self) -> Option<&analytics::HistoryAnalytics> {
        self.analytics.as_ref().filter(|_| !self.show_evidence)
    }

    fn active_analytics_mut(&mut self) -> Option<&mut analytics::HistoryAnalytics> {
        self.analytics.as_mut().filter(|_| !self.show_evidence)
    }
}

enum Change {
    RefreshSessions,
    OlderSessions,
    Open(HistorySelection),
    Navigate(HistorySelection),
    NavigateHost,
    SessionMode(HistorySelection),
    OlderHistory,
    LatestHistory,
    RefreshPermissions(Box<PermissionRoute>),
    MetricHistory {
        cancelled: bool,
    },
    ReviewVisibility,
    EvidenceInbox,
    DecisionHome,
    DecisionVisit,
    MarkReviewed(RecordedSession),
    AssistantAccess {
        grant: bool,
    },
    ReplyReveal,
    Work(Option<WorkAnchor>),
    ReviewCopy,
    ReviewExport(String),
    PromptPage(u64),
    PromptText(Box<(PromptEntry, u64, PromptReceiver)>),
    WorkflowResume(Box<RequestEntry>),
    RequestHandoff {
        request: Box<RequestEntry>,
        action: RequestHandoff,
    },
    RequestLive(Box<RequestEntry>),
    MoreRequests(RequestContinuation),
    WorkflowRetry {
        authority: WorkflowNotificationAuthority,
        key: [u8; 32],
        revision: u64,
        attempt: u64,
    },
    FindingSource {
        cancelled: bool,
    },
    InvestigationMetadata {
        cancelled: bool,
    },
    Investigation,
}

impl Change {
    fn replaceable(&self) -> bool {
        matches!(
            self,
            Self::OlderSessions
                | Self::Open(_)
                | Self::Navigate(_)
                | Self::NavigateHost
                | Self::SessionMode(_)
                | Self::OlderHistory
                | Self::LatestHistory
                | Self::RefreshPermissions(_)
                | Self::MetricHistory { .. }
                | Self::EvidenceInbox
                | Self::DecisionHome
                | Self::DecisionVisit
                | Self::PromptPage(_)
                | Self::PromptText(_)
                | Self::InvestigationMetadata { .. }
                | Self::RequestLive(_)
                | Self::MoreRequests(_)
                | Self::RequestHandoff {
                    action: RequestHandoff::Inspect,
                    ..
                }
        )
    }

    fn is_work(&self) -> bool {
        matches!(
            self,
            Self::Work(_)
                | Self::AssistantAccess { .. }
                | Self::ReplyReveal
                | Self::ReviewCopy
                | Self::ReviewExport(_)
                | Self::PromptPage(_)
                | Self::PromptText(_)
                | Self::WorkflowResume(_)
                | Self::RequestLive(_)
                | Self::RequestHandoff { .. }
                | Self::WorkflowRetry { .. }
        )
    }

    /// Navigation tied to the exact roster row must not outlive a newer
    /// selection. Global destinations and roster refreshes are not bound.
    fn bound_to_roster_selection(&self) -> bool {
        matches!(
            self,
            Self::Open(
                HistorySelection::Session(_, _)
                    | HistorySelection::ReviewEdits(_)
                    | HistorySelection::Turn(_)
                    | HistorySelection::TurnReview(_)
                    | HistorySelection::PermissionTimeline(_)
                    | HistorySelection::PermissionEvent(_)
            ) | Self::SessionMode(_)
        )
    }

    /// New navigation/content requests may replace an obsolete read instead
    /// of being deferred or silently dropped while it is loading.
    fn supersedes_pending_read(&self) -> bool {
        matches!(
            self,
            Self::RefreshSessions
                | Self::OlderSessions
                | Self::Open(_)
                | Self::Navigate(_)
                | Self::NavigateHost
                | Self::SessionMode(_)
                | Self::OlderHistory
                | Self::LatestHistory
                | Self::EvidenceInbox
                | Self::DecisionHome
                | Self::DecisionVisit
                | Self::ReplyReveal
                | Self::Work(_)
                | Self::PromptPage(_)
                | Self::PromptText(_)
                | Self::MoreRequests(_)
                | Self::FindingSource { .. }
                | Self::InvestigationMetadata { .. }
                | Self::Investigation
        )
    }

    /// Responses for these actions may safely be superseded by ordinary
    /// navigation; side-effecting commands keep their ordered response slot.
    fn supersedable_by_navigation(&self) -> bool {
        matches!(
            self,
            Self::RefreshSessions
                | Self::OlderSessions
                | Self::Open(_)
                | Self::Navigate(_)
                | Self::NavigateHost
                | Self::SessionMode(_)
                | Self::OlderHistory
                | Self::LatestHistory
                | Self::RefreshPermissions(_)
                | Self::MetricHistory { .. }
                | Self::EvidenceInbox
                | Self::DecisionHome
                | Self::DecisionVisit
                | Self::ReplyReveal
                | Self::Work(_)
                | Self::PromptPage(_)
                | Self::PromptText(_)
                | Self::RequestLive(_)
                | Self::MoreRequests(_)
                | Self::FindingSource { .. }
                | Self::InvestigationMetadata { .. }
                | Self::Investigation
        )
    }
}

#[derive(PartialEq)]
struct RosterStamp {
    generation: u64,
    selected: Option<(String, String, ReadSnapshot)>,
    show_more: bool,
    browsing_older: bool,
}

struct WorkspaceReaders {
    foreground: reader::Reader,
    refresh: reader::Reader,
}

#[derive(Debug, PartialEq)]
enum HomeSubject {
    Request(WorkAnchor, String, u32),
    MoreRequests,
    Review(WorkAnchor),
    Working(WorkAnchor),
}

impl HomeSubject {
    fn owner(&self) -> Option<&WorkAnchor> {
        match self {
            Self::Request(owner, ..) | Self::Review(owner) | Self::Working(owner) => Some(owner),
            Self::MoreRequests => None,
        }
    }
}

#[derive(Default)]
struct HomeCursor {
    active: bool,
    offset: usize,
    last_position: usize,
    subject: Option<HomeSubject>,
    frame_revision: Option<u64>,
    follow_resolution: bool,
    browsing_requests: bool,
}

#[derive(Clone, Copy, Debug)]
enum RequestHandoff {
    Inspect,
    Locate,
    Copy,
}

/// A local detail route over a retained occurrence; caller state is suspended,
/// not rebuilt, while the operator inspects it.
struct RequestDetail {
    request: RequestEntry,
    scroll: u16,
    caller: RequestCaller,
    caller_message: Option<String>,
    depth: usize,
    actions: RequestActions,
    status: RequestLiveStatus,
    coverage_incomplete: bool,
    watermark: Option<ReadSnapshot>,
}

enum RequestCaller {
    Home,
    Workflow(Box<Workbench>),
}

struct Workspace {
    readers: Option<WorkspaceReaders>,
    foreground_read: Option<(reader::Ticket, RosterStamp)>,
    roster_refresh: Option<(reader::Ticket, RosterStamp)>,
    enriching_roster: Option<usize>,
    view_io: view_io::ViewIo,
    agents: AgentList,
    home: HomeCursor,
    inbox_state: Option<evidence_inbox::InboxState>,
    decision_home: Option<evidence_inbox::decision_home::DecisionHomePresenter>,
    decision_health: Option<decision_health::DecisionHealthState>,
    decision_visits: Option<decision_visits::VisitState>,
    decision_reviews: std::collections::BTreeMap<
        agenturm_kernel::exception_candidates::ExceptionCandidateId,
        evidence_inbox::decision_review::DecisionReviewInput,
    >,
    decision_review: Option<evidence_inbox::decision_review::DecisionReviewState>,
    decision_home_notice: Option<String>,
    decision_sessions_loaded: usize,
    decision_source_failed: bool,
    decision_saved: bool,
    decision_loaded: bool,
    decision_full_loaded: bool,
    decision_selection_touched: bool,
    refresh_coordinator: DecisionRefreshCoordinator,
    next_refresh_generation: u64,
    active_refresh_generation: Option<u64>,
    manual_decision_refresh_notice: bool,
    candidate_home: bool,
    request_detail: Option<RequestDetail>,
    source: WorkspaceSource,
    newer_sessions: VecDeque<SessionCatalog>,
    browsing_older: bool,
    include_reviews: bool,
    history: Vec<HistoryView>,
    overview_cursor: usize,
    work: Option<Workbench>,
    investigation: Option<Investigation>,
    discard_work_result: bool,
    prompt_receiver: Option<PromptReceiver>,
    queued_prompt: Option<PromptEntry>,
    prompt: Option<PromptScreen>,
    prompt_nav: Option<prompt::PromptNavigator>,
    prompt_cursor: Option<crate::workbench::PromptHistoryCursor>,
    prompt_retry_cursor: Option<crate::workbench::PromptHistoryCursor>,
    deferred_prompt_read: Option<(PromptEntry, u64)>,
    redact_then_acknowledge: Option<mpsc::Sender<()>>,
    pending: Option<Change>,
    pending_since: Option<Instant>,
    /// Ordered-lane responses already superseded by a newer request. They are
    /// consumed in FIFO order and discarded by generation so they cannot clear
    /// or overwrite the active request.
    superseded_pending: VecDeque<(Change, Option<u64>)>,
    deferred_request: Option<(WorkspaceRequest, Change)>,
    message: Option<String>,
    refresh_after: Instant,
    roster_wake_at: Option<Instant>,
    initial_sessions_refresh: InitialSessionsRefresh,
    palette: palette::Palette,
    help: help::Help,
    inspect_picker: navigation::InspectPicker,
    pointer: navigation::Pointer,
    theme_request: bool,
    backfill: Option<BackfillProgress>,
    cancel_backfill: bool,
    tracing_available: bool,
    tracing_request: bool,
    first_visit: crate::first_visit::FirstVisit,
    privacy: PrivacyNotice,
    pending_task_search: bool,
    /// Exact Overview action target waiting for its local Activity page.
    pending_overview_jump: Option<OverviewActionTarget>,
    /// Bounded selected-turn excerpt state; exact identity and request
    /// generation fence late results and clear transient content on change.
    conversation: Option<ConversationPage>,
    conversation_key: Option<(WorkAnchor, ReadSnapshot, Option<String>)>,
    conversation_generation: u64,
    conversation_pending: Option<u64>,
    conversation_refresh_after: Instant,
    conversation_reload: bool,
    conversation_reload_after: Instant,
    pending_reply: Option<ReplyEntry>,
    assistant_access: assistant_access::AssistantAccess,
    /// Prevent simulated keys from re-entering the registry while a registered
    /// action delegates to a legacy handler.
    suppress_registry: bool,
    generation: u64,
    pending_generation: Option<u64>,
}

impl Workspace {
    fn new() -> Self {
        Self {
            readers: None,
            foreground_read: None,
            roster_refresh: None,
            enriching_roster: None,
            view_io: view_io::ViewIo::default(),
            agents: AgentList::default(),
            home: HomeCursor::default(),
            inbox_state: None,
            decision_home: None,
            decision_health: None,
            decision_visits: None,
            decision_reviews: std::collections::BTreeMap::new(),
            decision_review: None,
            decision_home_notice: None,
            decision_sessions_loaded: 0,
            decision_source_failed: false,
            decision_saved: false,
            decision_loaded: false,
            decision_full_loaded: false,
            decision_selection_touched: false,
            refresh_coordinator: DecisionRefreshCoordinator::new(),
            next_refresh_generation: 0,
            active_refresh_generation: None,
            manual_decision_refresh_notice: false,
            candidate_home: false,
            request_detail: None,
            source: WorkspaceSource::default(),
            newer_sessions: VecDeque::new(),
            browsing_older: false,
            include_reviews: false,
            history: Vec::new(),
            overview_cursor: 0,
            work: None,
            investigation: None,
            discard_work_result: false,
            prompt_receiver: None,
            queued_prompt: None,
            prompt: None,
            prompt_nav: None,
            prompt_cursor: None,
            prompt_retry_cursor: None,
            deferred_prompt_read: None,
            redact_then_acknowledge: None,
            pending: None,
            pending_since: None,
            superseded_pending: VecDeque::new(),
            deferred_request: None,
            message: None,
            refresh_after: Instant::now(),
            roster_wake_at: None,
            initial_sessions_refresh: InitialSessionsRefresh::default(),
            palette: palette::Palette::default(),
            help: help::Help::default(),
            inspect_picker: navigation::InspectPicker::default(),
            pointer: navigation::Pointer::default(),
            theme_request: false,
            backfill: None,
            cancel_backfill: false,
            tracing_available: false,
            tracing_request: false,
            first_visit: crate::first_visit::FirstVisit::new(false),
            privacy: PrivacyNotice::first_use(),
            pending_task_search: false,
            pending_overview_jump: None,
            conversation: None,
            conversation_key: None,
            conversation_generation: 0,
            conversation_pending: None,
            conversation_refresh_after: Instant::now(),
            conversation_reload: false,
            conversation_reload_after: Instant::now(),
            pending_reply: None,
            assistant_access: assistant_access::AssistantAccess::default(),
            suppress_registry: false,
            generation: 0,
            pending_generation: None,
        }
    }

    fn request(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        request: WorkspaceRequest,
        change: Change,
    ) {
        if matches!(change, Change::RefreshSessions) && self.readers.is_some() {
            self.roster_wake_at = None;
            self.enriching_roster = None;
            self.refresh_after = Instant::now() + REFRESH_INTERVAL;
            self.roster_refresh = self.roster_active().then(|| {
                let stamp = self.roster_stamp();
                let ticket = self.readers.as_ref().unwrap().refresh.submit(request);
                (ticket, stamp)
            });
            return;
        }
        if self.pending.is_some()
            && change.supersedes_pending_read()
            && !matches!(
                self.pending,
                Some(Change::InvestigationMetadata { cancelled: true })
            )
            && self
                .pending
                .as_ref()
                .is_some_and(Change::supersedable_by_navigation)
        {
            self.generation = self.generation.wrapping_add(1);
            self.supersede_pending_request();
        }
        if self.pending.is_some() && !self.cancel_foreground_read() {
            if matches!(
                self.pending,
                Some(Change::RefreshSessions | Change::InvestigationMetadata { cancelled: true })
            ) {
                self.deferred_request = Some((request, change));
            }
            return;
        }
        if self.enriching_roster.is_none() || matches!(change, Change::OlderSessions) {
            self.roster_refresh = None;
            self.enriching_roster = None;
        }
        if let Some(readers) = &self.readers
            && change.replaceable()
        {
            self.foreground_read = Some((readers.foreground.submit(request), self.roster_stamp()));
        } else if sender.send(request).is_err() {
            self.message = Some("History reader stopped".into());
            return;
        }
        if matches!(change, Change::RefreshSessions) {
            self.roster_wake_at = None;
        }
        self.pending = Some(change);
        self.pending_since = Some(Instant::now());
        self.pending_generation = Some(self.generation);
        self.message = None;
    }

    fn refresh_roster_if_due(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        roster_changed: Option<&RosterWakeSignal>,
        timings: bool,
    ) -> bool {
        // Leave notifications coalesced while either phase of a refresh is
        // active. Replacing a running read here can starve its enriched page.
        if !self.roster_active()
            || self.roster_refresh.is_some()
            || self.browsing_older
            || (self.home.active
                && (self.home.browsing_requests
                    || self.inbox_state.is_some()
                    || matches!(
                        self.pending,
                        Some(Change::EvidenceInbox | Change::DecisionHome | Change::DecisionVisit)
                    )))
            || self.agents.paused
        {
            return false;
        }
        let raised_at = roster_changed.and_then(RosterWakeSignal::take);
        let now = Instant::now();
        if raised_at.is_none() && now < self.refresh_after {
            return false;
        }
        self.refresh_after = now + REFRESH_INTERVAL;
        let request = if raised_at.is_none() && self.readers.is_some() {
            WorkspaceRequest::SessionsIfChanged
        } else {
            WorkspaceRequest::Sessions(None)
        };
        self.request(sender, request, Change::RefreshSessions);
        self.roster_wake_at = raised_at.filter(|_| timings);
        true
    }

    fn decision_home_refresh_mode(&self) -> Option<HomeRefreshMode> {
        if !self.candidate_home
            || !self.home.active
            || !(self.decision_home.is_some() || matches!(self.pending, Some(Change::DecisionHome)))
        {
            return None;
        }
        Some(if self.source == WorkspaceSource::Archive {
            HomeRefreshMode::SavedArchive
        } else {
            HomeRefreshMode::DecisionHome
        })
    }

    fn finish_decision_refresh(&mut self, applied: bool) {
        if let Some(generation) = self.active_refresh_generation.take() {
            self.refresh_coordinator
                .request_finished(generation, applied);
        }
        self.manual_decision_refresh_notice = false;
    }

    fn refresh_visible_if_due(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        _wake_at: Option<Instant>,
        _timings: bool,
    ) -> bool {
        let Some(mode) = self.decision_home_refresh_mode() else {
            return false;
        };
        let blocked_by_other_view = !self.history.is_empty()
            || self.request_detail.is_some()
            || self.work.is_some()
            || self.investigation.is_some()
            || self.prompt.is_some()
            || self.prompt_nav.is_some()
            || self.palette.is_open()
            || self.help.is_open()
            || self.inbox_state.is_some()
            || self.home.browsing_requests
            || self.decision_review.is_some()
            || self
                .decision_visits
                .as_ref()
                .is_some_and(|visits| visits.view == decision_visits::VisitView::Detail);
        let context = RefreshContext {
            now: Instant::now(),
            mode,
            home_in_flight: self.pending.is_some()
                || self.refresh_coordinator.is_in_flight()
                || self.foreground_read.is_some(),
            roster_in_flight: self.roster_refresh.is_some(),
            paused: self.agents.paused,
            manual_due: false,
            blocked_by_other_view,
        };
        match self.refresh_coordinator.decide(&context) {
            RefreshAction::RefreshDecisionHome => {
                let selected = self.decision_home.as_ref().and_then(|presenter| {
                    presenter.selected_row().map(|row| row.owner_key.clone())
                });
                let filter = self
                    .decision_home
                    .as_ref()
                    .map_or(evidence_inbox::InboxFilter::All, |presenter| {
                        presenter.navigation().filter()
                    });
                let manual_notice = std::mem::take(&mut self.manual_decision_refresh_notice);
                self.request(
                    sender,
                    WorkspaceRequest::DecisionHome {
                        saved: self.source == WorkspaceSource::Archive,
                        selected,
                        filter,
                    },
                    Change::DecisionHome,
                );
                if matches!(self.pending, Some(Change::DecisionHome)) {
                    self.next_refresh_generation = self.next_refresh_generation.wrapping_add(1);
                    if self.next_refresh_generation == 0 {
                        self.next_refresh_generation = 1;
                    }
                    let generation = self.next_refresh_generation;
                    self.active_refresh_generation = Some(generation);
                    self.refresh_coordinator.request_started(generation);
                    if manual_notice {
                        self.message = Some("Refreshing decision home…".into());
                    }
                    return true;
                }
                self.manual_decision_refresh_notice = false;
                false
            }
            RefreshAction::RefreshRoster | RefreshAction::None => {
                self.manual_decision_refresh_notice = false;
                false
            }
        }
    }

    fn roster_stamp(&self) -> RosterStamp {
        RosterStamp {
            generation: self.generation,
            selected: self
                .agents
                .current()
                .filter(|_| self.request_detail.is_none())
                .map(|row| {
                    (
                        row.harness_id.clone(),
                        row.session_id.clone(),
                        row.snapshot_id,
                    )
                }),
            show_more: self.agents.show_more_selected,
            browsing_older: self.browsing_older,
        }
    }

    fn roster_active(&self) -> bool {
        self.history.is_empty()
            && self.request_detail.is_none()
            && self.work.is_none()
            && self.investigation.is_none()
            && self.prompt.is_none()
            && self.prompt_nav.is_none()
            && self.pending.is_none()
            && !self.palette.is_open()
            && !self.help.is_open()
    }

    fn cancel_foreground_read(&mut self) -> bool {
        if self.foreground_read.take().is_none() {
            return false;
        }
        self.pending = None;
        self.pending_since = None;
        self.pending_generation = None;
        self.finish_decision_refresh(false);
        true
    }

    /// Remove the active request so an ordinary navigation/content change can
    /// take its place immediately. A foreground ticket is cancelled; an
    /// ordered response is queued for FIFO discard instead of being mistaken
    /// for the replacement response.
    fn supersede_pending_request(&mut self) {
        self.deferred_request = None;
        if self.foreground_read.take().is_some() {
            self.pending = None;
            self.pending_since = None;
            self.pending_generation = None;
            self.finish_decision_refresh(false);
            return;
        }
        if let Some(change) = self.pending.take() {
            let generation = self.pending_generation.take();
            self.pending_since = None;
            // A superseded private delivery must not surface on the new view.
            self.prompt_receiver = None;
            self.pending_reply = None;
            self.queued_prompt = None;
            let decision_home = matches!(change, Change::DecisionHome);
            self.superseded_pending.push_back((change, generation));
            if decision_home {
                self.finish_decision_refresh(false);
            }
        }
    }

    /// Begin an ordinary navigation/content change: bump the generation so
    /// any late result is fenced, then make room for the new request.
    fn begin_navigation_change(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.supersede_pending_request();
    }

    /// Escape cancels a pending navigation/content read instead of waiting
    /// for it or silently ignoring the key. Side-effecting commands keep
    /// their response slot.
    fn cancel_pending_read(&mut self) -> bool {
        if self.cancel_foreground_read() {
            return true;
        }
        if self
            .pending
            .as_ref()
            .is_some_and(Change::supersedable_by_navigation)
        {
            self.generation = self.generation.wrapping_add(1);
            self.supersede_pending_request();
            return true;
        }
        false
    }

    /// Roster selection changes are safe immediately. Only navigation already
    /// bound to the previous row is superseded; a background roster refresh
    /// keeps running and preserves the new selection on acceptance.
    fn roster_selection_changed(
        &mut self,
        previous: Option<(String, String)>,
        current: Option<(String, String)>,
    ) {
        if previous == current {
            return;
        }
        if self
            .pending
            .as_ref()
            .is_some_and(Change::bound_to_roster_selection)
        {
            self.generation = self.generation.wrapping_add(1);
            self.supersede_pending_request();
            self.message = None;
        }
    }

    fn reconcile_reads(&mut self) {
        if self.readers.is_none() {
            return;
        }
        let stamp = self.roster_stamp();
        if self.enriching_roster.is_none()
            && self
                .roster_refresh
                .as_ref()
                .is_some_and(|(_, expected)| *expected != stamp || !self.roster_active())
        {
            self.roster_refresh = None;
        }
        if self
            .foreground_read
            .as_ref()
            .is_some_and(|(_, expected)| *expected != stamp)
        {
            self.cancel_foreground_read();
        }
    }

    fn poll_readers(&mut self, roster_wake_render_at: &mut Option<Instant>) -> bool {
        let Some(readers) = &self.readers else {
            return false;
        };
        let foreground = readers.foreground.completed();
        let refresh = readers.refresh.completed();
        self.reconcile_reads();
        let foreground = foreground.is_some_and(|result| self.accept_read(result));
        let refresh = refresh.is_some_and(|completion| {
            let sessions = matches!(&completion.result, Ok(WorkspaceResponse::Sessions(_)));
            let changed = self.accept_refresh(completion);
            if changed && sessions {
                *roster_wake_render_at = self.roster_wake_at.take();
            }
            changed
        });
        foreground || refresh
    }

    fn accept_read(&mut self, completion: reader::Completion) -> bool {
        if !self
            .foreground_read
            .as_ref()
            .is_some_and(|(ticket, expected)| {
                Arc::ptr_eq(&ticket.0, &completion.cancelled) && *expected == self.roster_stamp()
            })
        {
            return false;
        }
        if !completion.finished {
            let Ok(WorkspaceResponse::DecisionHome(page)) = completion.result else {
                return false;
            };
            if !page.progressive || !matches!(self.pending, Some(Change::DecisionHome)) {
                return false;
            }
            // Very small bounded pages reach complete evidence almost
            // immediately. Keep the loading frame until that full response
            // instead of flashing a pending-evidence summary first.
            if page.sessions_loaded <= 4 {
                return false;
            }
            self.apply_decision_home_progress(*page);
            return true;
        }
        self.foreground_read = None;
        self.finish_active(completion.result);
        true
    }

    fn accept_refresh(&mut self, completion: reader::Completion) -> bool {
        if !self
            .roster_refresh
            .as_ref()
            .is_some_and(|(ticket, expected)| {
                Arc::ptr_eq(&ticket.0, &completion.cancelled)
                    && (self.enriching_roster.is_some()
                        || (self.roster_active() && *expected == self.roster_stamp()))
            })
        {
            return false;
        }
        if completion.finished {
            self.roster_refresh = None;
            if let Some(base_len) = self.enriching_roster.take() {
                self.refresh_after = Instant::now() + REFRESH_INTERVAL;
                return match completion.result {
                    Ok(WorkspaceResponse::Sessions(catalog)) => {
                        self.agents.enrich(catalog, base_len)
                    }
                    _ => false,
                };
            }
            self.finish_refresh(completion.result);
            return true;
        }
        let Ok(WorkspaceResponse::Sessions(catalog)) = completion.result else {
            return false;
        };
        let base_len = catalog.sessions.len();
        if self
            .agents
            .catalog
            .as_ref()
            .is_some_and(|current| AgentList::matches_base(current, &catalog, base_len))
        {
            // Refresh metadata without flashing a basic page over existing labels.
            self.enriching_roster = Some(base_len);
            return false;
        }
        // A label/status-filtered view must not jump while those inputs are
        // still unknown. Wait for the final page in that case.
        if self
            .agents
            .catalog
            .as_ref()
            .is_none_or(|p| p.sessions.is_empty())
            || (self.agents.filter == Filter::All
                && self.agents.time_scope == TimeScope::History
                && self.agents.search.is_empty()
                && !self.agents.failed_runs_only
                && self.agents.session_scope.is_none())
        {
            self.finish_refresh(Ok(WorkspaceResponse::Sessions(catalog)));
            self.enriching_roster = Some(base_len);
            return true;
        }
        false
    }

    fn append_request_page(
        &mut self,
        from: &RequestContinuation,
        rows: Vec<RecordedSession>,
        next: Option<RequestContinuation>,
        partial: bool,
    ) {
        let Some(mut catalog) = self.agents.catalog.clone() else {
            return;
        };
        if !self.home.active
            || catalog.request_continuation.as_ref() != Some(from)
            || next
                .as_ref()
                .is_some_and(|next| next.proof != from.proof || next.token == from.token)
            || rows.iter().any(|row| {
                row.snapshot_id != from.proof.snapshot_id
                    || row.history_identity != from.proof.history_identity
                    || row.pending_requests.iter().any(|entry| {
                        entry.proof != from.proof
                            || entry.owner.source != row.harness_id
                            || entry.owner.session != row.session_id
                    })
            })
        {
            return;
        }
        let selected_more = self.home.subject == Some(HomeSubject::MoreRequests);
        let mut identities = catalog
            .sessions
            .iter()
            .enumerate()
            .map(|(index, row)| (session_key(row), index))
            .collect::<HashMap<_, _>>();
        let mut appended = Vec::new();
        for mut row in rows {
            let key = session_key(&row);
            if let Some(index) = identities.get(&key).copied() {
                let target = &mut catalog.sessions[index];
                for entry in row.pending_requests.drain(..) {
                    if !target.pending_requests.iter().any(|existing| {
                        existing.owner == entry.owner
                            && existing.event_id == entry.event_id
                            && existing.revision == entry.revision
                    }) {
                        appended.push(HomeSubject::Request(
                            entry.owner.clone(),
                            entry.event_id.clone(),
                            entry.revision,
                        ));
                        target.pending_requests.push(entry);
                    }
                }
            } else {
                appended.extend(row.pending_requests.iter().map(|entry| {
                    HomeSubject::Request(
                        entry.owner.clone(),
                        entry.event_id.clone(),
                        entry.revision,
                    )
                }));
                identities.insert(key, catalog.sessions.len());
                catalog.sessions.push(row);
            }
        }
        catalog.request_continuation = next;
        if partial {
            for row in &mut catalog.sessions {
                row.pending_status_known = false;
            }
            catalog.notice = Some(match catalog.notice.as_deref() {
                Some(notice) => format!("{notice} · Request history incomplete"),
                None => "Request history incomplete".into(),
            });
        }
        self.agents.update(catalog);
        self.home.browsing_requests = true;
        self.message = Some(
            if partial {
                "Request history incomplete · R refresh"
            } else {
                "Paged snapshot · R refresh"
            }
            .into(),
        );
        if selected_more {
            let position = self.agents.home_sections.rows().position(|row| {
                self.home_subject(row)
                    .is_some_and(|subject| appended.contains(&subject))
            });
            if let Some(position) = position {
                let notice = self.message.take();
                self.home_select(position);
                self.message = notice;
            }
        }
    }

    fn finish_refresh(&mut self, result: Result<WorkspaceResponse, String>) {
        self.refresh_after = Instant::now() + REFRESH_INTERVAL;
        match result {
            Ok(WorkspaceResponse::Sessions(catalog)) => {
                self.refresh_after = Instant::now()
                    + self
                        .initial_sessions_refresh
                        .interval_after_response(catalog.sessions.is_empty());
                if self.agents.update(catalog) {
                    self.message = Some(
                        "The selected session left this page · kept the nearest recorded row"
                            .into(),
                    );
                }
                if self.home.active
                    && self.home.follow_resolution
                    && matches!(
                        self.agents.home_sections.request_coverage,
                        command_center::RequestCoverage::Known
                            | command_center::RequestCoverage::EmptyCatalog
                    )
                {
                    self.home.follow_resolution = false;
                    if let Some(position) = self.home_matching_position() {
                        self.home_select(position);
                    } else {
                        let position = self.home_position();
                        self.home_select(position);
                        self.message =
                            Some("The selected task left Home · kept the nearest row".into());
                    }
                }
                self.browsing_older = false;
                self.newer_sessions.clear();
            }
            Ok(WorkspaceResponse::SessionsUnchanged) => {}
            Err(error) => {
                self.message = Some(public_diagnostic(error, "Could not refresh sessions"));
            }
            _ => self.message = Some("History reader returned an unexpected response".into()),
        }
    }

    /// Consume an ordered-lane response. Superseded responses still arrive
    /// before the replacement in FIFO order; popping one must never clear or
    /// apply to the active request.
    fn finish(&mut self, result: Result<WorkspaceResponse, String>) {
        if let Some((change, generation)) = self.superseded_pending.pop_front() {
            self.finish_detached(change, generation, result);
            return;
        }
        self.finish_active(result);
    }

    /// Consume the response for the active foreground/ordered request.
    fn finish_active(&mut self, result: Result<WorkspaceResponse, String>) {
        let Some(change) = self.pending.take() else {
            return;
        };
        self.pending_since = None;
        let generation = self.pending_generation.take();
        self.finish_detached(change, generation, result);
    }

    fn finish_detached(
        &mut self,
        change: Change,
        generation: Option<u64>,
        result: Result<WorkspaceResponse, String>,
    ) {
        self.refresh_after = Instant::now() + REFRESH_INTERVAL;
        if matches!(change, Change::InvestigationMetadata { cancelled: true }) {
            return;
        }
        if generation.is_some_and(|generation| generation != self.generation) {
            self.discard_work_result = false;
            if matches!(change, Change::DecisionHome) && self.pending.is_none() {
                self.finish_decision_refresh(false);
            }
            if !matches!(
                change,
                Change::RequestLive(_)
                    | Change::RequestHandoff { .. }
                    | Change::RefreshPermissions(_)
            ) && self.pending.is_none()
            {
                self.message =
                    Some("Discarded a late response for a closed or superseded view".into());
            }
            return;
        }
        if matches!(&result, Ok(WorkspaceResponse::History(_))) {
            self.reset_conversation();
        }
        if change.is_work() && std::mem::take(&mut self.discard_work_result) {
            return;
        }
        if let Change::MetricHistory { cancelled } = change {
            if !cancelled {
                self.finish_metric_read(result);
            }
            return;
        }
        if matches!(change, Change::FindingSource { cancelled: true }) {
            return;
        }
        if matches!(
            change,
            Change::Investigation | Change::InvestigationMetadata { .. }
        ) && self.investigation.is_none()
        {
            return;
        }
        if let Change::RequestHandoff { request, action } = change {
            self.finish_request_handoff(&request, action, result);
            return;
        }
        if let Change::RequestLive(request) = change {
            self.finish_request_status(&request, result);
            return;
        }
        match (change, result) {
            (Change::RefreshPermissions(expected), result) => {
                self.finish_permission_refresh(&expected, result)
            }
            (Change::RefreshSessions, result) => self.finish_refresh(result),
            (
                Change::MoreRequests(expected),
                Ok(WorkspaceResponse::MoreRequests {
                    from,
                    rows,
                    next,
                    partial,
                }),
            ) => {
                if expected == from {
                    self.append_request_page(&expected, rows, next, partial);
                }
            }
            (Change::PromptText(read), result) => self.finish_prompt_text(*read, result),
            (Change::PromptPage(_), Err(error)) => {
                if let Some(nav) = &mut self.prompt_nav {
                    nav.fail(error);
                }
            }
            (Change::FindingSource { cancelled: false }, Err(error))
                if error == crate::FINDING_PERMISSION_REQUIRED =>
            {
                self.prompt_receiver = None;
                if let Some(browser) = self
                    .history
                    .last_mut()
                    .and_then(|view| view.page.active_findings())
                {
                    browser.mark_selected_permission_required();
                }
                self.message = Some(error);
            }
            (Change::DecisionHome, Err(error)) if self.candidate_home => {
                let reduction = agenturm_kernel::exception_candidates::reduce_exception_candidates(
                    &[],
                    &[],
                    false,
                );
                let queue = evidence_inbox::InboxQueue::build(
                    &reduction,
                    &evidence_inbox::InboxCatalog::default(),
                    &evidence_inbox::InboxRouteLookup::default(),
                );
                let input = evidence_inbox::decision_home::DecisionHomeInput::new(
                    queue,
                    evidence_inbox::InboxAvailability::Ready,
                )
                .with_source_label(if self.source == WorkspaceSource::Archive {
                    "Saved history"
                } else {
                    "Live"
                });
                let mut presenter =
                    evidence_inbox::decision_home::DecisionHomePresenter::new(input);
                presenter.set_exit_route(evidence_inbox::DecisionExitRoute::Agents);
                self.decision_home = Some(presenter);
                self.decision_health = None;
                self.decision_visits = None;
                self.decision_reviews.clear();
                self.decision_review = None;
                self.decision_home_notice = None;
                self.decision_sessions_loaded = 0;
                self.decision_source_failed = true;
                self.decision_saved = self.source == WorkspaceSource::Archive;
                self.decision_loaded = true;
                self.decision_full_loaded = false;
                self.decision_selection_touched = false;
                self.home.active = true;
                self.message = Some(public_diagnostic(error, "Could not load decision history"));
                self.finish_decision_refresh(true);
            }
            (change, Err(error)) => {
                let error = public_diagnostic(
                    error,
                    "Could not load the selected history or complete the action",
                );
                if matches!(change, Change::AssistantAccess { .. }) {
                    self.assistant_access.close();
                }
                let failed_reply_read = self.pending_reply.is_some()
                    || self
                        .prompt_receiver
                        .as_ref()
                        .is_some_and(|receiver| receiver.kind == PromptKind::AgentReply);
                if failed_reply_read {
                    // A denied or stale fresh read must clear the cached
                    // excerpt and reader immediately, never leave old text.
                    self.drop_conversation_cache(Some(&error));
                } else {
                    self.prompt_receiver = None;
                    self.pending_reply = None;
                }
                if let Some(form) = &mut self.view_io.review_form {
                    form.message = Some(error.clone());
                }
                self.message = Some(error);
                self.pending_overview_jump = None;
            }
            (
                Change::ReviewVisibility,
                Ok(WorkspaceResponse::ReviewVisibility(include_reviews)),
            ) => {
                self.include_reviews = include_reviews;
                if let Some(current) = self.history.last().map(|view| view.selection.clone()) {
                    self.history.clear();
                    self.deferred_request = Some((
                        self.history_request(current.clone(), None),
                        Change::Open(current),
                    ));
                }
                self.message = Some(if include_reviews {
                    "Showing captured internal review metadata in history".into()
                } else {
                    "Internal review metadata hidden".into()
                });
            }
            (Change::OlderSessions, Ok(WorkspaceResponse::Sessions(catalog))) => {
                if let Some(previous) = self.agents.catalog.take() {
                    push_cached(&mut self.newer_sessions, previous);
                }
                self.agents.update(catalog);
                self.browsing_older = true;
            }
            (Change::Open(selection), Ok(WorkspaceResponse::History(page))) => {
                let overview_jump = self.pending_overview_jump.take();
                let mut next = HistoryView::new(selection, page);
                let mut jump_failed = false;
                if let Some(target) = &overview_jump {
                    if next.page.ui.focus_work_log_target(target) {
                        self.message = None;
                    } else {
                        jump_failed = true;
                    }
                }
                if overview_jump.is_none()
                    && matches!(
                        next.selection,
                        HistorySelection::Session(_, SessionView::Activity)
                            | HistorySelection::All(WorkspaceView::Activity)
                    )
                {
                    next.page.ui.select_latest_action();
                }
                if jump_failed {
                    self.message = Some(
                        "Selected evidence is not on this recorded page · stayed on Overview"
                            .into(),
                    );
                } else {
                    if matches!(next.selection, HistorySelection::McpSearch { .. })
                        && let Some(previous) = self.history.last()
                    {
                        next.page
                            .operation_table
                            .inherit_server_filters(&previous.page.operation_table);
                    }
                    self.history.push(next);
                }
            }
            (Change::Navigate(selection), Ok(WorkspaceResponse::History(page))) => {
                self.history.clear();
                self.history.push(HistoryView::new(selection, page));
            }
            (
                Change::NavigateHost,
                Ok(WorkspaceResponse::Work(data @ WorkResult::HostHistory(_))),
            ) => {
                self.history.clear();
                self.work = Some(Workbench::new(data, None));
            }
            (Change::SessionMode(selection), Ok(WorkspaceResponse::History(page))) => {
                let requested = match &selection {
                    HistorySelection::Session(_, view) => Some(*view),
                    _ => None,
                };
                let next = HistoryView::new(selection, page);
                let missing = next.page.ui.panes.is_empty()
                    && next.active_analytics().is_none()
                    && !matches!(
                        requested,
                        Some(SessionView::Mcp | SessionView::Permissions | SessionView::Review)
                    );
                let selected_title = next.page.ui.selected_title().map(str::to_owned);
                if let Some(view) = self.history.last_mut() {
                    *view = next;
                } else {
                    self.history.push(next);
                }
                if missing {
                    let label = requested
                        .and_then(inspector::Tab::from_view)
                        .map_or("This section", inspector::Tab::label);
                    self.message = Some(match selected_title {
                        Some(title) => {
                            format!("{label} is not available for this session · kept {title}")
                        }
                        None => format!("{label} is not available for this session"),
                    });
                }
            }
            (
                change @ (Change::OlderHistory | Change::LatestHistory),
                Ok(WorkspaceResponse::History(mut page)),
            ) => {
                let mut missing_pane = None;
                if let Some(view) = self.history.last_mut() {
                    if matches!(change, Change::LatestHistory) {
                        view.analytics =
                            analytics::HistoryAnalytics::take(&view.selection, &mut page);
                        view.show_evidence &= view.analytics.is_some();
                    }
                    let previous_title = view.page.ui.selected_title().map(str::to_owned);
                    let previous_scroll = view.page.ui.scroll;
                    let previous_index = view.page.ui.selected;
                    let mut next = HistoryView::make_page(&view.selection, page);
                    if matches!(change, Change::OlderHistory) {
                        next.review_before = view.page.ui.older_cursor().cloned();
                    }
                    let metrics = previous_title.as_deref() == Some("Metrics")
                        && matches!(
                            view.selection,
                            HistorySelection::All(WorkspaceView::Metrics)
                                | HistorySelection::Session(_, SessionView::Metrics)
                        );
                    let restored = if metrics {
                        next.ui.select_metrics();
                        true
                    } else {
                        next.ui
                            .restore_view(previous_title.as_deref(), previous_scroll)
                    };
                    if !restored && previous_title.is_some() {
                        // Deterministic nearby selection: keep the prior row
                        // position when the exact pane identity disappeared.
                        next.ui.selected =
                            previous_index.min(next.ui.panes.len().saturating_sub(1));
                        next.ui.restore_view(None, 0);
                        missing_pane = previous_title;
                    }
                    next.inherit_filters(&view.page);
                    if matches!(change, Change::OlderHistory) {
                        push_cached(&mut view.newer, std::mem::replace(&mut view.page, next));
                    } else {
                        view.newer.clear();
                        view.page = next;
                    }
                }
                if let Some(title) = missing_pane {
                    self.message = Some(format!(
                        "{title} is no longer in this page · kept the nearest view"
                    ));
                }
            }
            (Change::MarkReviewed(session), Ok(WorkspaceResponse::ReviewSaved)) => {
                let identity = session_key(&session);
                let mut updated = false;
                if let Some(catalog) = &mut self.agents.catalog {
                    for row in &mut catalog.sessions {
                        if crate::reviewed::mark_reviewed_if_current(&session, row) {
                            updated = true;
                        }
                    }
                }
                if let Some(view) = self.history.last_mut()
                    && let HistorySelection::Session(row, _) = &mut view.selection
                {
                    crate::reviewed::mark_reviewed_if_current(&session, row);
                }
                if updated {
                    // Home For review is derived from the catalog. Remove the
                    // just-acknowledged row without changing its outcome.
                    self.agents.home_sections =
                        HomeSections::from_catalog(self.agents.catalog.as_ref());
                    self.agents.apply_filters(Some(&identity));
                }
                self.message = Some("Review saved for this evidence".into());
            }
            (Change::ReplyReveal, Ok(WorkspaceResponse::Work(WorkResult::Status(_)))) => {
                // The frame is delivered asynchronously through the existing
                // reader channel; keep the receiver and exact pending reply
                // until poll_prompt_delivery accepts or discards it.
            }
            (
                Change::AssistantAccess { grant },
                Ok(WorkspaceResponse::Work(WorkResult::Status(status))),
            ) => {
                self.message = Some(if status.is_empty() {
                    if grant {
                        "Agent reply access approved for this exact source".into()
                    } else {
                        "Agent reply access revoked for this exact source".into()
                    }
                } else {
                    status
                });
                self.drop_conversation_cache(None);
            }
            (
                Change::Work(_)
                | Change::WorkflowResume(_)
                | Change::FindingSource { .. }
                | Change::InvestigationMetadata { .. }
                | Change::Investigation,
                Ok(WorkspaceResponse::Work(WorkResult::Status(status))),
            ) => {
                self.prompt_receiver = None;
                if status.starts_with("Saved loaded metadata view to ") {
                    self.view_io.form = None;
                    self.view_io.review_form = None;
                }
                if status.starts_with("Saved Markdown and HTML to ")
                    && let Some(work) = &mut self.work
                {
                    work.finish_export();
                }
                self.message = (!status.is_empty()).then_some(status);
            }
            (
                Change::Investigation | Change::InvestigationMetadata { .. },
                Ok(WorkspaceResponse::Work(WorkResult::Investigation(page))),
            ) => {
                if let Some(investigation) = &mut self.investigation {
                    investigation.apply_failure_incidents(page.failure_incidents.clone());
                    investigation.apply(*page);
                }
            }
            (
                Change::InvestigationMetadata { .. },
                Ok(WorkspaceResponse::Work(WorkResult::InvestigationTurns {
                    turns,
                    has_more,
                    next_before,
                })),
            ) => {
                if let Some(investigation) = &mut self.investigation {
                    investigation.apply_worker_turns(turns, has_more, next_before);
                }
            }
            (
                Change::WorkflowResume(expected),
                Ok(WorkspaceResponse::Work(WorkResult::WorkflowResume(receipt))),
            ) => {
                let result = self
                    .work
                    .as_mut()
                    .filter(|_| *expected == receipt.request)
                    .ok_or("The selected workflow request changed")
                    .and_then(|work| work.accept_resume(receipt));
                match result.map_err(str::to_owned) {
                    Ok(command) => self.queue_clipboard_copy(
                        Some(&command),
                        view_io::ClipboardSubject::ResumeCommand,
                    ),
                    Err(error) => self.message = Some(error),
                }
            }
            (
                Change::WorkflowRetry {
                    authority,
                    key,
                    revision,
                    attempt,
                },
                Ok(WorkspaceResponse::Work(WorkResult::WorkflowDeliveryUpdated(updated))),
            ) => {
                let result = self
                    .work
                    .as_mut()
                    .filter(|_| {
                        updated.authority == authority
                            && updated.key == key
                            && updated.policy_revision == revision
                            && attempt.checked_add(1) == Some(updated.attempt)
                    })
                    .ok_or("The workflow delivery receipt changed")
                    .and_then(|work| work.accept_delivery(&updated));
                self.message = Some(match result {
                    Ok(state) => format!("Notification retry · {state}"),
                    Err(error) => error.into(),
                });
            }
            (_, Ok(WorkspaceResponse::Work(WorkResult::WorkflowDeliveryUpdated(_)))) => {
                self.message = Some("No matching workflow retry was requested".into());
            }
            (Change::Work(_), Ok(WorkspaceResponse::Work(WorkResult::Seen(entry)))) => {
                if let Some(work) = &mut self.work {
                    work.note_seen(&entry);
                }
                let identity = (entry.owner.source.clone(), entry.owner.session.clone());
                if let Some(row) = self.agents.catalog.as_mut().and_then(|catalog| {
                    catalog
                        .sessions
                        .iter_mut()
                        .find(|row| session_key(row) == identity)
                }) && let Some(request) = row.pending_requests.iter_mut().find(|request| {
                    request.owner == entry.owner
                        && request.event_id == entry.event_id
                        && request.revision == entry.revision
                        && request.proof.history_identity == entry.proof.history_identity
                        && request.proof.snapshot_id.incarnation()
                            == entry.proof.snapshot_id.incarnation()
                }) {
                    request.seen = true;
                    self.agents.apply_filters(Some(&identity));
                }
                self.message = Some(
                    "Marked seen. The request stays open until its source records resolution."
                        .into(),
                );
            }
            (
                Change::ReviewCopy,
                Ok(WorkspaceResponse::Work(WorkResult::ReviewDocument { text, scope, .. })),
            ) => self
                .queue_clipboard_copy(Some(&text), view_io::ClipboardSubject::ReviewReceipt(scope)),
            (
                Change::ReviewExport(directory),
                Ok(WorkspaceResponse::Work(WorkResult::ReviewDocument { scope, .. })),
            ) => {
                self.view_io.review_form = None;
                self.message = Some(format!(
                    "Saved review.md, review.html and review.json to {directory} · {scope}"
                ));
            }
            (
                Change::Work(Some(anchor)),
                Ok(WorkspaceResponse::Work(WorkResult::Prompts(entries))),
            ) => {
                // Compatibility metadata-only result: no availability or page
                // proof was supplied, so do not offer a captured-text read.
                let scope =
                    prompt::PromptScope::session(&anchor, prompt::PromptCapture::MetadataOnly);
                let mut nav = prompt::PromptNavigator::new(scope);
                let token = nav.begin_load();
                let requests = entries
                    .iter()
                    .map(prompt::PromptRequest::from)
                    .collect::<Vec<_>>();
                nav.accept_page(token, requests, prompt::PromptPageMeta::default());
                nav.unavailable(
                    "This reader did not supply prompt capability or retained-page facts",
                );
                self.prompt_nav = Some(nav);
                self.work = None;
                self.message = None;
            }
            (Change::Work(_), Ok(WorkspaceResponse::Work(WorkResult::PromptHistory(page)))) => {
                let capture = prompt::PromptCapture::Unknown;
                let mut nav = prompt::PromptNavigator::new(prompt::PromptScope::session(
                    &page.anchor,
                    capture,
                ));
                let token = nav.begin_load();
                self.prompt_nav = Some(nav);
                self.prompt_cursor = None;
                self.prompt_retry_cursor = None;
                self.accept_prompt_page(token, page, true);
                self.work = None;
            }
            (
                Change::PromptPage(token),
                Ok(WorkspaceResponse::Work(WorkResult::PromptHistory(page))),
            ) => self.accept_prompt_page(token, page, false),
            (
                Change::PromptPage(token),
                Ok(WorkspaceResponse::Work(WorkResult::Prompts(entries))),
            ) => {
                if let Some(nav) = &mut self.prompt_nav {
                    nav.set_capture(prompt::PromptCapture::MetadataOnly);
                    nav.accept_page(
                        token,
                        entries.iter().map(prompt::PromptRequest::from).collect(),
                        prompt::PromptPageMeta::default(),
                    );
                    nav.unavailable(
                        "This reader did not supply prompt capability or retained-page facts",
                    );
                }
            }
            (Change::PromptPage(_), Ok(_)) => {
                if let Some(nav) = &mut self.prompt_nav {
                    nav.fail("Prompt reader returned an unexpected page");
                }
            }
            (Change::EvidenceInbox, Ok(WorkspaceResponse::EvidenceInbox(state))) => {
                self.inbox_state = Some(*state);
                self.message = None;
            }
            (Change::DecisionHome, Ok(WorkspaceResponse::DecisionHome(page))) => {
                self.apply_decision_home(*page);
                self.finish_decision_refresh(true);
            }
            (Change::DecisionVisit, Ok(WorkspaceResponse::DecisionVisitState(state))) => {
                self.decision_visits = Some(*state);
            }
            (Change::Work(target), Ok(WorkspaceResponse::Work(data))) => {
                if let Some(work) = &mut self.work {
                    work.apply(data);
                } else {
                    self.work = Some(Workbench::new(data, target));
                }
                if std::mem::take(&mut self.pending_task_search)
                    && let Some(work) = &mut self.work
                {
                    work.start_task_search();
                }
            }
            _ => self.message = Some("History reader returned an unexpected response".into()),
        }
    }

    fn history_request(
        &self,
        selection: HistorySelection,
        before: Option<ObservationPosition>,
    ) -> WorkspaceRequest {
        WorkspaceRequest::History {
            selection,
            before,
            include_reviews: self.include_reviews,
        }
    }

    fn current_overview_conversation(&self) -> Option<(WorkAnchor, ReadSnapshot, Option<String>)> {
        let view = self.history.last()?;
        let HistorySelection::Session(session, SessionView::Overview) = &view.selection else {
            return None;
        };
        Some((
            WorkAnchor {
                source: session.harness_id.clone(),
                session: session.session_id.clone(),
                worker: session.worker_id.clone(),
                // Overview preserves the earliest assignment across the
                // selected session/worker; exact turn inspection carries an
                // explicit turn only in its own scoped request.
                turn: None,
            },
            view.page.snapshot_id,
            view.page.history_identity.clone(),
        ))
    }

    fn clear_conversation_ui(&mut self) {
        for view in &mut self.history {
            view.page.ui.clear_overview_conversation();
        }
    }

    fn close_agent_reply_display(&mut self, reason: Option<&str>) {
        if self.prompt.is_some() && self.pending_reply.is_some() {
            self.dismiss_prompt();
        }
        self.prompt_receiver = None;
        self.pending_reply = None;
        if let Some(reason) = reason {
            self.message = Some(reason.into());
        }
    }

    /// Escape on a pending reply read closes the excerpt/reader layer without
    /// popping the underlying history page and fences its late delivery.
    fn cancel_pending_reply(&mut self) -> bool {
        let pending = self.pending_reply.is_some()
            || self
                .prompt_receiver
                .as_ref()
                .is_some_and(|receiver| receiver.kind == PromptKind::AgentReply);
        if !pending {
            return false;
        }
        self.close_agent_reply_display(None);
        if matches!(self.pending, Some(Change::ReplyReveal)) {
            self.generation = self.generation.wrapping_add(1);
            self.supersede_pending_request();
        }
        true
    }

    fn drop_conversation_cache(&mut self, reason: Option<&str>) {
        self.close_agent_reply_display(reason);
        self.clear_conversation_ui();
        self.conversation = None;
        self.conversation_key = None;
        self.conversation_pending = None;
        self.conversation_reload = false;
        self.assistant_access.close();
        self.conversation_generation = self.conversation_generation.wrapping_add(1).max(1);
        self.conversation_refresh_after = Instant::now();
    }

    fn reset_conversation(&mut self) {
        self.close_agent_reply_display(None);
        self.conversation = None;
        self.conversation_key = None;
        self.conversation_pending = None;
        self.conversation_reload = false;
        self.assistant_access.close();
        self.conversation_generation = self.conversation_generation.wrapping_add(1).max(1);
        self.conversation_refresh_after = Instant::now();
        self.clear_conversation_ui();
    }

    fn send_conversation_request(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        anchor: WorkAnchor,
        snapshot_id: ReadSnapshot,
        history_identity: Option<String>,
    ) -> bool {
        self.conversation_generation = self.conversation_generation.wrapping_add(1).max(1);
        let generation = self.conversation_generation;
        let request = WorkspaceRequest::Work(WorkCommand::Conversation {
            anchor,
            snapshot_id,
            history_identity,
            request_generation: generation,
        });
        if sender.send(request).is_err() {
            self.conversation_key = None;
            self.conversation_pending = None;
            return false;
        }
        self.conversation_pending = Some(generation);
        self.conversation_refresh_after = Instant::now() + CONVERSATION_REFRESH_INTERVAL;
        true
    }

    /// Request bounded excerpts for the exact selected Overview page through
    /// the ordered loader lane so navigation and upstream reads stay free.
    /// While Overview is visible, a lightweight metadata refresh detects
    /// external revocation without a per-frame database read.
    fn maybe_request_conversation(&mut self, sender: &mpsc::Sender<WorkspaceRequest>) -> bool {
        if self.conversation_reload {
            if self.pending.is_some()
                || Instant::now() < self.conversation_reload_after
                || self.history.is_empty()
            {
                return false;
            }
            let selection = self.history.last().unwrap().selection.clone();
            self.conversation_reload = false;
            self.conversation_reload_after = Instant::now() + CONVERSATION_REFRESH_INTERVAL;
            self.conversation_refresh_after = Instant::now() + CONVERSATION_REFRESH_INTERVAL;
            // Ordinary snapshot advances reload the selected page once instead
            // of painting stale placeholders until a manual refresh.
            self.request(
                sender,
                self.history_request(selection, None),
                Change::LatestHistory,
            );
            return true;
        }
        let current = self.current_overview_conversation();
        if current.as_ref() != self.conversation_key.as_ref() {
            self.conversation_generation = self.conversation_generation.wrapping_add(1).max(1);
            self.conversation = None;
            self.conversation_pending = None;
            self.conversation_reload = false;
            self.assistant_access.close();
            self.close_agent_reply_display(None);
            self.clear_conversation_ui();
            self.conversation_key = current.clone();
            let Some((anchor, snapshot_id, history_identity)) = current else {
                return true;
            };
            return self.send_conversation_request(sender, anchor, snapshot_id, history_identity);
        }
        let Some((anchor, snapshot_id, history_identity)) = current else {
            return false;
        };
        if self.conversation_pending.is_some()
            || self.pending.is_some()
            || Instant::now() < self.conversation_refresh_after
        {
            return false;
        }
        // Periodic permission refresh must not force an idle redraw by itself;
        // an actual permission/content change returns true from acceptance.
        let _ = self.send_conversation_request(sender, anchor, snapshot_id, history_identity);
        false
    }

    fn finish_conversation_result(&mut self, result: Result<WorkspaceResponse, String>) -> bool {
        match result {
            Ok(WorkspaceResponse::Work(WorkResult::Conversation(page))) => {
                self.accept_conversation_page(*page)
            }
            Ok(_) => false,
            Err(_) => {
                // Conversation requests are unsolicited on the ordered lane.
                // Drop the failure without attributing it to a newer selection,
                // and never keep a stale excerpt behind it.
                if self.conversation_pending.take().is_some() {
                    let had_content = self.conversation.is_some()
                        || self
                            .history
                            .last()
                            .is_some_and(|view| view.page.ui.overview_reply_available());
                    self.drop_conversation_cache(None);
                    self.conversation_refresh_after = Instant::now() + CONVERSATION_RETRY_INTERVAL;
                    self.message = Some(
                        "Conversation excerpts could not be refreshed · prior excerpt cleared"
                            .into(),
                    );
                    return had_content;
                }
                false
            }
        }
    }

    fn accept_conversation_page(&mut self, page: ConversationPage) -> bool {
        if self.conversation_pending != Some(page.request_generation) {
            return false;
        }
        let Some(current) = self.current_overview_conversation() else {
            return false;
        };
        if current.0 != page.anchor
            || current.1 != page.snapshot_id
            || current.2 != page.history_identity
        {
            return false;
        }
        if conversation_page_requires_reload(&page) {
            self.conversation_pending = None;
            self.conversation_reload = true;
            self.conversation_refresh_after = Instant::now() + CONVERSATION_REFRESH_INTERVAL;
            return true;
        }
        self.conversation_pending = None;
        self.conversation_refresh_after = Instant::now() + CONVERSATION_REFRESH_INTERVAL;
        let old = self.conversation.take();
        let old_reply_available = old.as_ref().is_some_and(page_reply_available);
        let new_reply_available = page_reply_available(&page);
        let old_granted = old
            .as_ref()
            .and_then(|previous| previous.access.as_ref())
            .is_some_and(|access| access.granted);
        let new_granted = page.access.as_ref().is_some_and(|access| access.granted);
        let access_changed = old
            .as_ref()
            .is_some_and(|previous| previous.access != page.access);
        let grant_changed = old.is_some() && old_granted != new_granted;
        let reply_changed = old.as_ref().is_some_and(|previous| {
            previous.reply != page.reply || previous.reply_entry != page.reply_entry
        });
        let display_changed = old.as_ref().is_none_or(|previous| {
            previous.access != page.access
                || previous.request != page.request
                || previous.latest_instruction != page.latest_instruction
                || previous.pending_question != page.pending_question
                || previous.reply != page.reply
                || previous.reply_entry != page.reply_entry
                || previous.truncated != page.truncated
                || previous.notice != page.notice
        });
        if old.is_some()
            && (grant_changed || reply_changed || (old_reply_available && !new_reply_available))
        {
            // A permission change or failed fresh proof clears the visible
            // answer, reader, pending delivery and cached prefix immediately.
            let reason = if !new_reply_available && old_reply_available {
                Some("Agent reply is no longer available · cleared the prior answer")
            } else if grant_changed {
                Some("Agent reply access changed · refreshed from the current source")
            } else {
                None
            };
            self.close_agent_reply_display(reason);
            self.clear_conversation_ui();
        }
        if old.is_some() && access_changed {
            self.assistant_access.close();
        }
        let pending_display = self
            .history
            .last()
            .map(|view| pending_reply_display(view, &page))
            .unwrap_or(PendingReplyDisplay::NoReplyCaptured);
        let (rows, reply_available) = compose_conversation_rows(&page, pending_display);
        let reply_key = reply_available && page.reply_entry.is_some();
        if let Some(view) = self.history.last_mut() {
            view.page.ui.set_overview_conversation(rows, reply_key);
        }
        self.conversation = Some(page);
        old.is_none() || display_changed
    }

    fn current_reply_entry(&self) -> Option<ReplyEntry> {
        let page = self.conversation.as_ref()?;
        let current = self.current_overview_conversation()?;
        if current.0 != page.anchor
            || current.1 != page.snapshot_id
            || current.2 != page.history_identity
        {
            return None;
        }
        let reply = page.reply.as_ref()?;
        if reply.state != ConversationPartState::Available || reply.excerpt.is_none() {
            return None;
        }
        page.reply_entry.clone()
    }

    fn current_overview_access(&self) -> Option<ConversationAccess> {
        let page = self.conversation.as_ref()?;
        let current = self.current_overview_conversation()?;
        if current.0 != page.anchor
            || current.1 != page.snapshot_id
            || current.2 != page.history_identity
        {
            return None;
        }
        page.access.clone()
    }

    fn request_assistant_access(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        source_id: String,
        grant: bool,
    ) {
        if self
            .pending
            .as_ref()
            .is_some_and(Change::supersedable_by_navigation)
        {
            self.generation = self.generation.wrapping_add(1);
            self.supersede_pending_request();
        }
        if self.pending.is_some() {
            return;
        }
        self.request(
            sender,
            WorkspaceRequest::Work(WorkCommand::SetAssistantReplyGrant { source_id, grant }),
            Change::AssistantAccess { grant },
        );
    }

    fn open_reply(&mut self, sender: &mpsc::Sender<WorkspaceRequest>, entry: ReplyEntry) {
        // Opening the selected reply supersedes an obsolete content read; a
        // late delivery for an earlier selection is fenced by the generation.
        self.generation = self.generation.wrapping_add(1);
        self.supersede_pending_request();
        let (delivery, receiver) = prompt_channel(PromptKind::AgentReply);
        self.prompt_receiver = Some(receiver);
        self.pending_reply = Some(entry.clone());
        self.request(
            sender,
            WorkspaceRequest::Work(WorkCommand::RevealReply(Box::new(entry), delivery)),
            Change::ReplyReveal,
        );
    }

    fn toggle_review_visibility(&mut self, sender: &mpsc::Sender<WorkspaceRequest>) {
        self.request(
            sender,
            WorkspaceRequest::ReviewVisibility(!self.include_reviews),
            Change::ReviewVisibility,
        );
    }

    fn open(&mut self, sender: &mpsc::Sender<WorkspaceRequest>, selection: HistorySelection) {
        if matches!(selection, HistorySelection::All(WorkspaceView::Overview)) {
            self.overview_cursor = 0;
        }
        self.pending_overview_jump = None;
        self.close_prompts();
        self.begin_navigation_change();
        self.drop_conversation_cache(None);
        self.request(
            sender,
            self.history_request(selection.clone(), None),
            Change::Open(selection),
        );
    }

    fn switch_view(&mut self, sender: &mpsc::Sender<WorkspaceRequest>, destination: Destination) {
        if let Some(work) = self.work.as_ref() {
            if work.is_host_view() {
                if destination == Destination::Host || self.pending.is_some() {
                    return;
                }
            } else if work.editing() {
                return;
            }
            self.work = None;
            self.message = None;
            self.history.clear();
            self.generation = self.generation.wrapping_add(1);
        }
        if self.pending.is_none()
            && let Some(HistoryView {
                selection: selection @ HistorySelection::All(_),
                ..
            }) = self.history.last()
            && navigation::destination(selection) == destination
        {
            return;
        }
        self.navigate(sender, destination);
    }

    fn navigate(&mut self, sender: &mpsc::Sender<WorkspaceRequest>, destination: Destination) {
        self.close_prompts();
        self.request_detail = None;
        self.begin_navigation_change();
        self.drop_conversation_cache(None);
        let view = match destination {
            Destination::Home | Destination::Agents => {
                let home = destination == Destination::Home;
                self.home.active = home;
                self.home.browsing_requests = false;
                self.home.frame_revision = None;
                self.history.clear();
                self.inbox_state = None;
                self.decision_home = None;
                self.decision_health = None;
                self.decision_visits = None;
                self.decision_reviews.clear();
                self.decision_review = None;
                self.decision_home_notice = None;
                self.decision_sessions_loaded = 0;
                self.decision_source_failed = false;
                self.decision_loaded = false;
                self.decision_full_loaded = false;
                self.decision_selection_touched = false;
                self.message = None;
                if home && evidence_inbox_opt_in() {
                    self.request(
                        sender,
                        WorkspaceRequest::EvidenceInbox,
                        Change::EvidenceInbox,
                    );
                    if self.pending.is_some() {
                        self.message = Some("Loading review inbox…".into());
                    }
                } else if home && self.candidate_home {
                    self.request(
                        sender,
                        WorkspaceRequest::DecisionHome {
                            saved: self.source == WorkspaceSource::Archive,
                            selected: None,
                            filter: evidence_inbox::InboxFilter::All,
                        },
                        Change::DecisionHome,
                    );
                    if self.pending.is_some() {
                        self.message = Some("Loading decision home…".into());
                    }
                }
                return;
            }
            Destination::Host => {
                self.request(
                    sender,
                    WorkspaceRequest::Work(WorkCommand::HostHistory(None)),
                    Change::NavigateHost,
                );
                return;
            }
            Destination::Activity => WorkspaceView::Activity,
            Destination::Mcp => WorkspaceView::Mcp,
            Destination::Traces => WorkspaceView::Traces,
            Destination::Metrics => WorkspaceView::Metrics,
            Destination::Findings => WorkspaceView::Findings,
            Destination::Operations => WorkspaceView::Operations,
            Destination::Usage => WorkspaceView::Usage,
        };
        let selection = HistorySelection::All(view);
        self.request(
            sender,
            self.history_request(selection.clone(), None),
            Change::Navigate(selection),
        );
    }

    fn home_subject(&self, row: HomeRow) -> Option<HomeSubject> {
        if row == HomeRow::MoreRequests {
            return Some(HomeSubject::MoreRequests);
        }
        let session = self.agents.catalog.as_ref()?.sessions.get(row.session()?)?;
        Some(match row {
            HomeRow::MoreRequests => unreachable!(),
            HomeRow::Request { request, .. } => {
                let request = session.pending_requests.get(request)?;
                HomeSubject::Request(
                    request.owner.clone(),
                    request.event_id.clone(),
                    request.revision,
                )
            }
            HomeRow::Review { .. } => {
                let turn = &session.home_evidence.review.as_ref()?.turn;
                HomeSubject::Review(WorkAnchor {
                    source: turn.harness_id.clone(),
                    session: turn.session_id.clone(),
                    worker: turn.worker_id.clone(),
                    turn: Some(turn.turn_id.clone()),
                })
            }
            HomeRow::Working { .. } => {
                let mut owner = WorkAnchor::from(session);
                owner.turn.clone_from(&session.turn_id);
                HomeSubject::Working(owner)
            }
        })
    }

    fn home_matching_position(&self) -> Option<usize> {
        let selected = self.home.subject.as_ref()?;
        let mut exact = None;
        let mut same_turn = None;
        let mut same_task = None;
        let owner = selected.owner();
        for (position, row) in self.agents.home_sections.rows().enumerate() {
            let Some(subject) = self.home_subject(row) else {
                continue;
            };
            if &subject == selected {
                exact = Some(position);
                break;
            }
            let Some((owner, other)) = owner.zip(subject.owner()) else {
                continue;
            };
            if owner == other {
                same_turn.get_or_insert(position);
            } else if !matches!(subject, HomeSubject::Request(..))
                && owner.source == other.source
                && owner.session == other.session
                && owner.worker == other.worker
            {
                same_task.get_or_insert(position);
            }
        }
        exact.or(same_turn).or(same_task)
    }

    fn home_position(&self) -> usize {
        self.home_matching_position().unwrap_or_else(|| {
            self.home
                .last_position
                .min(self.agents.home_sections.rows().count().saturating_sub(1))
        })
    }

    fn home_select(&mut self, index: usize) -> Option<HomeRow> {
        let row = self.agents.home_sections.rows().nth(index)?;
        self.home.last_position = index;
        self.home.follow_resolution = false;
        self.home.subject = self.home_subject(row);
        self.message = None;
        Some(row)
    }

    fn home_open(&mut self, sender: &mpsc::Sender<WorkspaceRequest>, index: usize) {
        let Some(row) = self.home_select(index) else {
            return;
        };
        if row == HomeRow::MoreRequests {
            if let Some(cursor) = self
                .agents
                .catalog
                .as_ref()
                .and_then(|catalog| catalog.request_continuation.clone())
            {
                self.begin_navigation_change();
                self.request(
                    sender,
                    WorkspaceRequest::MoreRequests(cursor.clone()),
                    Change::MoreRequests(cursor),
                );
                if self.pending.is_some() {
                    self.message = Some("Loading more requests…".into());
                }
            }
            return;
        }
        let Some(session) = row
            .session()
            .and_then(|index| self.agents.catalog.as_ref()?.sessions.get(index))
        else {
            return;
        };
        let selection = match row {
            HomeRow::MoreRequests => unreachable!(),
            HomeRow::Request { request, .. } => {
                if let Some(request) = session.pending_requests.get(request).cloned() {
                    self.open_request(sender, request, RequestCaller::Home);
                }
                return;
            }
            HomeRow::Review { .. } => {
                let Some(review) = &session.home_evidence.review else {
                    return;
                };
                HistorySelection::TurnReview(Box::new(review.turn.clone()))
            }
            HomeRow::Working { .. } => {
                HistorySelection::Session(session.clone(), SessionView::Overview)
            }
        };
        self.open(sender, selection);
    }

    fn open_request(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        request: RequestEntry,
        caller: RequestCaller,
    ) {
        self.generation = self.generation.wrapping_add(1);
        self.supersede_pending_request();
        self.request_detail = Some(RequestDetail {
            request,
            scroll: 0,
            caller,
            caller_message: self.message.take(),
            depth: self.history.len(),
            actions: RequestActions::default(),
            status: RequestLiveStatus::Pending,
            coverage_incomplete: false,
            watermark: None,
        });
        if self.source == WorkspaceSource::Live && self.readers.is_some() {
            self.request_handoff(sender, RequestHandoff::Inspect);
        }
    }

    fn refresh_request_if_due(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        wake: Option<&RosterWakeSignal>,
    ) -> bool {
        if self.source != WorkspaceSource::Live
            || self.pending.is_some()
            || self.agents.paused
            || self.palette.is_open()
            || self.help.is_open()
        {
            return false;
        }
        let Some(detail) = self
            .request_detail
            .as_ref()
            .filter(|detail| detail.depth == self.history.len())
        else {
            return false;
        };
        if wake.and_then(RosterWakeSignal::take).is_none() && Instant::now() < self.refresh_after {
            return false;
        }
        self.refresh_after = Instant::now() + REFRESH_INTERVAL;
        let request = Box::new(detail.request.clone());
        self.request(
            sender,
            WorkspaceRequest::Work(WorkCommand::RequestStatus(request.clone())),
            Change::RequestLive(request),
        );
        true
    }

    fn finish_request_status(
        &mut self,
        expected: &RequestEntry,
        result: Result<WorkspaceResponse, String>,
    ) {
        if self.source != WorkspaceSource::Live {
            return;
        }
        let Some(detail) = self
            .request_detail
            .as_mut()
            .filter(|detail| &detail.request == expected)
        else {
            return;
        };
        let (watermark, status) = match result {
            Ok(WorkspaceResponse::Work(WorkResult::RequestStatus {
                request,
                watermark,
                status,
            })) if request.as_ref() == expected => (watermark, status),
            Err(_) => (None, RequestLiveStatus::Incomplete),
            _ => return,
        };
        if watermark.is_some_and(|next| {
            next.incarnation() != expected.proof.snapshot_id.incarnation()
                || next.watermark() < expected.proof.snapshot_id.watermark()
                || detail
                    .watermark
                    .is_some_and(|prior| next.watermark() < prior.watermark())
        }) {
            return;
        }
        if status == RequestLiveStatus::Incomplete {
            detail.coverage_incomplete = true;
            detail.actions = RequestActions::default();
            return;
        }
        let Some(watermark) = watermark else {
            return;
        };
        detail.watermark = Some(watermark);
        detail.status = status;
        detail.coverage_incomplete = false;
        if status != RequestLiveStatus::Pending {
            detail.actions = RequestActions::default();
        }
    }

    fn request_handoff(&mut self, sender: &mpsc::Sender<WorkspaceRequest>, action: RequestHandoff) {
        let Some(detail) = self
            .request_detail
            .as_ref()
            .filter(|detail| detail.depth == self.history.len())
        else {
            return;
        };
        if self.pending.is_some() {
            return;
        }
        let request = detail.request.clone();
        let command = match action {
            RequestHandoff::Inspect => WorkCommand::RequestActions(Box::new(request.clone())),
            RequestHandoff::Locate if detail.actions.locate => WorkCommand::Locate(request.clone()),
            RequestHandoff::Copy if detail.actions.copy_resume => {
                WorkCommand::WorkflowResume(request.clone())
            }
            _ => return,
        };
        self.request(
            sender,
            WorkspaceRequest::Work(command),
            Change::RequestHandoff {
                request: Box::new(request),
                action,
            },
        );
    }

    fn finish_request_handoff(
        &mut self,
        expected: &RequestEntry,
        action: RequestHandoff,
        result: Result<WorkspaceResponse, String>,
    ) {
        let Some(detail) = self
            .request_detail
            .as_mut()
            .filter(|detail| &detail.request == expected)
        else {
            return;
        };
        match (action, result) {
            (
                RequestHandoff::Inspect,
                Ok(WorkspaceResponse::Work(WorkResult::RequestActions { request, actions })),
            ) if request.as_ref() == expected => {
                detail.actions = actions;
            }
            (RequestHandoff::Locate, Ok(WorkspaceResponse::Work(WorkResult::Status(status)))) => {
                self.message = Some(public_diagnostic(status, "Verified terminal located"));
            }
            (
                RequestHandoff::Copy,
                Ok(WorkspaceResponse::Work(WorkResult::WorkflowResume(receipt))),
            ) if &receipt.request == expected => {
                match receipt
                    .command()
                    .ok_or_else(|| "Native resume is unavailable for this request".to_owned())
                {
                    Ok(command) => self.queue_clipboard_copy(
                        Some(&command),
                        view_io::ClipboardSubject::ResumeCommand,
                    ),
                    Err(error) => self.message = Some(error),
                }
            }
            (RequestHandoff::Locate, Err(_)) => {
                self.message = Some("No terminal could be verified for this request".into());
            }
            (RequestHandoff::Copy, Err(_)) => {
                self.message = Some("Could not verify a resume command for this request".into());
            }
            _ => {}
        }
    }

    fn request_parent(&self, request: &RequestEntry) -> Option<&RecordedSession> {
        let worker = request.owner.worker.as_ref()?;
        let sessions = &self.agents.catalog.as_ref()?.sessions;
        let child = sessions.iter().find(|row| {
            row.harness_id == request.owner.source
                && row.session_id == request.owner.session
                && row.worker_id.as_ref() == Some(worker)
                && row.relationship_kind == Some(RelationshipKind::Delegated)
        })?;
        let parent = child.parent_session_id.as_ref()?;
        sessions.iter().find(|row| {
            row.harness_id == child.harness_id
                && row.session_id == *parent
                && row.worker_id.is_none()
                && row.snapshot_id == child.snapshot_id
                && row.history_identity == child.history_identity
        })
    }

    fn close_request(&mut self) {
        if let Some(detail) = self.request_detail.take() {
            if let RequestCaller::Workflow(work) = detail.caller {
                self.work = Some(*work);
            } else if !detail.coverage_incomplete && detail.status != RequestLiveStatus::Pending {
                self.home.follow_resolution = true;
                self.home.browsing_requests = false;
            }
            self.message = detail.caller_message;
            self.refresh_after = Instant::now();
            self.generation = self.generation.wrapping_add(1);
        }
    }

    fn activate_decision_home(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        request: evidence_inbox::InboxActionRequest,
    ) {
        if request.action.target.scope().session_id.is_some() {
            self.activate_inbox(sender, request);
        } else {
            self.message = Some(format!(
                "Selected action: {}",
                visible_text(&request.action.label)
            ));
        }
    }

    /// Build the exact history target from the Decision Home review when the
    /// roster catalog has not loaded yet (Decision Home opens before Agents).
    fn session_from_decision_target(
        &self,
        target: &evidence_inbox::decision_review::DecisionReviewWorkLogTarget,
    ) -> Option<RecordedSession> {
        let session_id = target.scope.session_id.clone()?;
        let snapshot_id = target.snapshot_id?;
        Some(RecordedSession {
            harness_id: target.scope.source_id.as_str().to_owned(),
            provider_display_name: None,
            session_id,
            worker_id: target.scope.worker_id.clone(),
            task_title: None,
            native_context: None,
            project_path: None,
            project_origin: None,
            updated_at_unix_ns: 0,
            snapshot_id,
            state: None,
            reason: None,
            turn_id: target.scope.turn_id.clone(),
            worker_failures: Vec::new(),
            worker_failures_truncated: false,
            parent_session_id: None,
            relationship_kind: None,
            review_version: ReviewVersion {
                receipt_sequence: 0,
                retained_observations: 0,
            },
            reviewed: false,
            review_status_known: false,
            pending_status_known: true,
            history_identity: None,
            pending_requests: Vec::new(),
            home_evidence: HomeEvidence::default(),
        })
    }

    fn activate_decision_review(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        action: evidence_inbox::decision_review::DecisionReviewAction,
    ) {
        match action {
            evidence_inbox::decision_review::DecisionReviewAction::InspectRetainedFailure {
                request,
                ..
            }
            | evidence_inbox::decision_review::DecisionReviewAction::OpenReview { request }
            | evidence_inbox::decision_review::DecisionReviewAction::Existing { request } => {
                self.activate_inbox(sender, *request);
            }
            evidence_inbox::decision_review::DecisionReviewAction::OpenWorkLog { target } => {
                // Keep the review presenter alive so Back from the exact
                // session activity restores the originating alert. The review's
                // safe subject supplies the admitted task title when the roster
                // catalog has not loaded yet.
                let reviewed_task = self
                    .decision_review
                    .as_ref()
                    .map(|state| state.review().subject.task.trim().to_owned())
                    .filter(|task| {
                        !task.is_empty()
                            && !task.starts_with('…')
                            && task != "Untitled task"
                            && task != "Unknown runtime"
                    });
                let row = self
                    .agents
                    .catalog
                    .as_ref()
                    .and_then(|catalog| {
                        catalog.sessions.iter().find(|row| {
                            row.harness_id == target.scope.source_id.as_str()
                                && Some(row.session_id.as_str())
                                    == target.scope.session_id.as_deref()
                                && row.worker_id == target.scope.worker_id
                        })
                    })
                    .cloned()
                    .or_else(|| self.session_from_decision_target(&target));
                match row {
                    Some(mut row) => {
                        if row.task_title.is_none()
                            && let Some(task) = reviewed_task
                        {
                            row.task_title = Some(task.into());
                        }
                        self.message = None;
                        self.open(
                            sender,
                            HistorySelection::Session(row, SessionView::Activity),
                        );
                    }
                    None => {
                        self.message = Some(
                            "That selected run is no longer on the loaded page · kept the review"
                                .into(),
                        );
                    }
                }
            }
        }
    }

    fn handle_visit_event(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        event: decision_visits::VisitEvent,
    ) {
        match event {
            decision_visits::VisitEvent::None
            | decision_visits::VisitEvent::OpenDetail
            | decision_visits::VisitEvent::Back => {}
            decision_visits::VisitEvent::Exit => {
                self.decision_visits = None;
                self.decision_review = None;
                self.decision_home = None;
                self.decision_health = None;
                self.home.active = false;
                self.navigate(sender, Destination::Agents);
            }
            decision_visits::VisitEvent::Acknowledge(request) => {
                self.request(
                    sender,
                    WorkspaceRequest::DecisionVisitAck {
                        saved: self.source == WorkspaceSource::Archive,
                        request,
                    },
                    Change::DecisionVisit,
                );
                if self.pending.is_some() {
                    self.message = Some("Marking reviewed…".into());
                }
            }
            decision_visits::VisitEvent::Undo(request) => {
                self.request(
                    sender,
                    WorkspaceRequest::DecisionVisitUndo {
                        saved: self.source == WorkspaceSource::Archive,
                        request,
                    },
                    Change::DecisionVisit,
                );
                if self.pending.is_some() {
                    self.message = Some("Undoing review…".into());
                }
            }
        }
    }

    fn activate_inbox(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        request: evidence_inbox::InboxActionRequest,
    ) {
        let target = request.action.target;
        match target {
            evidence_inbox::InboxActionTarget::Request { scope, fact } => {
                let entry = self.agents.catalog.as_ref().and_then(|catalog| {
                    for session in &catalog.sessions {
                        if session.harness_id != scope.source_id.as_str()
                            || Some(session.session_id.as_str()) != scope.session_id.as_deref()
                        {
                            continue;
                        }
                        for entry in &session.pending_requests {
                            if entry.owner.source == scope.source_id.as_str()
                                && Some(entry.owner.session.as_str()) == scope.session_id.as_deref()
                                && entry.owner.worker == scope.worker_id
                                && fact.as_ref().is_none_or(|fact| {
                                    entry.event_id == fact.event_id
                                        && entry.revision == fact.revision
                                })
                            {
                                return Some(entry.clone());
                            }
                        }
                    }
                    None
                });
                if let Some(entry) = entry {
                    self.open_request(sender, entry, RequestCaller::Home);
                } else {
                    self.message =
                        Some("The selected request is no longer in this recorded page".into());
                }
            }
            evidence_inbox::InboxActionTarget::ReviewChronology { scope, evidence } => {
                if let Some(turn) = self.inbox_turn(&scope, &evidence) {
                    self.home.active = true;
                    self.open(sender, HistorySelection::TurnReview(Box::new(turn)));
                } else {
                    self.message =
                        Some("Exact turn chronology is unavailable for this scope".into());
                }
            }
            evidence_inbox::InboxActionTarget::RecordedFailure { scope, evidence } => {
                let session = self.inbox_session(&scope);
                let anchor = WorkAnchor {
                    source: scope.source_id.as_str().to_owned(),
                    session: scope.session_id.clone().unwrap_or_default(),
                    worker: scope.worker_id.clone(),
                    turn: scope.turn_id.clone(),
                };
                let history_identity = session.and_then(|row| row.history_identity.clone());
                let snapshot_id = evidence
                    .first()
                    .and_then(|reference| reference.fact.snapshot_id)
                    .or_else(|| session.map(|row| row.snapshot_id));
                let Some(snapshot_id) = snapshot_id else {
                    self.message =
                        Some("Recorded failure evidence has no readable snapshot".into());
                    return;
                };
                let local_history_file = self
                    .agents
                    .catalog
                    .as_ref()
                    .and_then(|catalog| catalog.local_history_file);
                let investigation = Investigation::recorded_failures(
                    anchor,
                    history_identity,
                    snapshot_id,
                    local_history_file,
                );
                self.start_investigation(sender, investigation);
            }
            evidence_inbox::InboxActionTarget::CollectionDiagnostics { .. } => {
                self.open_collection_diagnostics();
            }
            evidence_inbox::InboxActionTarget::VerifiedNativeReturn { .. }
            | evidence_inbox::InboxActionTarget::SafeResumeCopy { .. } => {
                self.message = Some(
                    "No verified native route is attached to this read-only inbox snapshot; no command was executed"
                        .into(),
                );
            }
        }
    }

    fn inbox_session(
        &self,
        scope: &agenturm_kernel::exception_candidates::ExceptionScope,
    ) -> Option<&RecordedSession> {
        let catalog = self.agents.catalog.as_ref()?;
        let session_id = scope.session_id.as_deref()?;
        catalog.sessions.iter().find(|row| {
            row.harness_id == scope.source_id.as_str()
                && row.session_id == session_id
                && (row.worker_id == scope.worker_id || row.worker_id.is_none())
        })
    }

    fn inbox_turn(
        &self,
        scope: &agenturm_kernel::exception_candidates::ExceptionScope,
        evidence: &[agenturm_kernel::evidence_contracts::EvidenceReference],
    ) -> Option<RecordedTurn> {
        let session = self.inbox_session(scope);
        if let Some(review) = session.and_then(|row| row.home_evidence.review.as_deref())
            && review.turn.worker_id == scope.worker_id
            && scope
                .turn_id
                .as_deref()
                .is_none_or(|turn| review.turn.turn_id == turn)
        {
            return Some(review.turn.clone());
        }
        let turn_id = scope
            .turn_id
            .clone()
            .or_else(|| session.and_then(|row| row.turn_id.clone()))?;
        let snapshot_id = evidence
            .first()
            .and_then(|reference| reference.fact.snapshot_id)
            .or_else(|| session.map(|row| row.snapshot_id))?;
        let observed_at_unix_ns = evidence
            .first()
            .and_then(|reference| reference.fact.observed_at_unix_ns)
            .or_else(|| session.map(|row| row.updated_at_unix_ns))
            .unwrap_or(0);
        Some(RecordedTurn {
            harness_id: scope.source_id.as_str().to_owned(),
            session_id: scope.session_id.clone()?,
            turn_id,
            worker_id: scope.worker_id.clone(),
            snapshot_id,
            observed_at_unix_ns,
            lifecycle: None,
        })
    }

    fn home_key(&mut self, sender: &mpsc::Sender<WorkspaceRequest>, code: KeyCode) -> bool {
        let position = self.home_position();
        let last = self.agents.home_sections.rows().count().saturating_sub(1);
        match code {
            KeyCode::Char('q') => return true,
            KeyCode::Enter => self.home_open(sender, position),
            KeyCode::Up | KeyCode::Char('k') => {
                self.home_select(position.saturating_sub(1));
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.home_select((position + 1).min(last));
            }
            KeyCode::Home => {
                self.home_select(0);
            }
            KeyCode::End => {
                self.home_select(last);
            }
            KeyCode::Char('w') => self.request(
                sender,
                WorkspaceRequest::Work(WorkCommand::Workflow),
                Change::Work(None),
            ),
            KeyCode::Char('R') => {
                self.home.browsing_requests = false;
                self.request(
                    sender,
                    WorkspaceRequest::Sessions(None),
                    Change::RefreshSessions,
                );
            }
            KeyCode::Esc => self.switch_view(sender, Destination::Agents),
            // Home is independent of roster filters. Keyboard and palette
            // shortcuts must show the list being changed, not filter it offscreen.
            KeyCode::Char('T' | 'O' | 'E' | 'S' | 'Y' | '!' | 'a' | '/' | 'G' | 'f' | 'F')
            | KeyCode::Tab
            | KeyCode::BackTab => {
                self.navigate(sender, Destination::Agents);
                return self.agent_key(sender, plain_code(code));
            }
            _ => {
                if let Some(destination) = keymap::destination(code) {
                    self.switch_view(sender, destination);
                }
            }
        }
        false
    }

    fn select_session_mode(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        session: RecordedSession,
        mode: SessionView,
    ) {
        let selection = HistorySelection::Session(session, mode);
        self.close_prompts();
        self.begin_navigation_change();
        self.drop_conversation_cache(None);
        self.request(
            sender,
            self.history_request(selection.clone(), None),
            Change::SessionMode(selection),
        );
    }

    fn overview_summary(&self) -> loaded_view::workspace_summary::WorkspaceSummary {
        self.agents.catalog.as_ref().map_or_else(
            loaded_view::workspace_summary::WorkspaceSummary::default,
            |catalog| {
                loaded_view::workspace_summary::WorkspaceSummary::from_sessions(&catalog.sessions)
            },
        )
    }

    fn overview_key(&mut self, sender: &mpsc::Sender<WorkspaceRequest>, code: KeyCode) -> bool {
        let summary = self.overview_summary();
        let total: usize = summary.groups.iter().map(|group| group.entries.len()).sum();
        match code {
            KeyCode::Down | KeyCode::Char('j') => {
                self.overview_cursor = (self.overview_cursor + 1).min(total.saturating_sub(1));
                self.message = None;
                true
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.overview_cursor = self.overview_cursor.saturating_sub(1);
                self.message = None;
                true
            }
            KeyCode::Home => {
                self.overview_cursor = 0;
                self.message = None;
                true
            }
            KeyCode::End => {
                self.overview_cursor = total.saturating_sub(1);
                self.message = None;
                true
            }
            KeyCode::Enter => {
                let selected = self.overview_cursor.min(total.saturating_sub(1));
                let entry = summary
                    .groups
                    .iter()
                    .flat_map(|group| group.entries.iter())
                    .nth(selected)
                    .cloned();
                let Some(entry) = entry else {
                    self.message = Some("No run is listed in this workspace overview".into());
                    return true;
                };
                let row = self
                    .agents
                    .catalog
                    .as_ref()
                    .and_then(|catalog| entry.resolve_run(&catalog.sessions).cloned());
                match row {
                    Some(row) => {
                        self.message = None;
                        self.open(
                            sender,
                            HistorySelection::Session(row, SessionView::Overview),
                        );
                    }
                    None => {
                        self.message = Some(
                            "That run is no longer on the loaded page · kept the overview".into(),
                        );
                    }
                }
                true
            }
            _ => false,
        }
    }

    fn inspector_session(&self) -> Option<(&RecordedSession, SessionView)> {
        match self.history.last().map(|view| &view.selection) {
            Some(HistorySelection::Session(row, view))
                if inspector::Tab::from_view(*view).is_some() =>
            {
                Some((row, *view))
            }
            _ => None,
        }
    }

    /// Two loaded runs with the same title and project need runtime, worker
    /// or update time to stay distinguishable on the header.
    fn inspector_header_collision(&self) -> bool {
        let Some(HistorySelection::Session(session, _)) =
            self.history.last().map(|view| &view.selection)
        else {
            return false;
        };
        let Some(catalog) = self.agents.catalog.as_ref() else {
            return false;
        };
        let name = self.agents.catalog_labels.session_name(session);
        let project = command_center::project(session);
        catalog
            .sessions
            .iter()
            .filter(|row| {
                self.agents.catalog_labels.session_name(row) == name
                    && command_center::project(row) == project
            })
            .take(2)
            .count()
            > 1
    }

    fn inspector_tab(&self) -> inspector::Tab {
        if self.prompt_nav.is_some() {
            return inspector::Tab::Prompts;
        }
        if let Some(Change::SessionMode(HistorySelection::Session(_, mode))) = &self.pending
            && let Some(tab) = inspector::Tab::from_view(*mode)
        {
            return tab;
        }
        self.inspector_session()
            .and_then(|(_, mode)| inspector::Tab::from_view(mode))
            .unwrap_or_default()
    }

    fn open_prompts(&mut self, sender: &mpsc::Sender<WorkspaceRequest>, anchor: WorkAnchor) {
        self.show_prompts(sender, anchor, true);
    }

    fn show_prompts(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        anchor: WorkAnchor,
        direct: bool,
    ) {
        self.deferred_prompt_read = None;
        self.prompt_cursor = None;
        self.prompt_retry_cursor = None;
        let mut nav = prompt::PromptNavigator::new(prompt::PromptScope::session(
            &anchor,
            prompt::PromptCapture::Unknown,
        ));
        if direct {
            nav.open_direct();
        }
        let token = nav.begin_load();
        self.prompt_nav = Some(nav);
        self.begin_navigation_change();
        self.request(
            sender,
            WorkspaceRequest::Work(WorkCommand::Prompts(anchor)),
            Change::PromptPage(token),
        );
    }

    fn close_prompts(&mut self) {
        if self.prompt_nav.take().is_none() {
            return;
        }
        if matches!(
            self.pending,
            Some(Change::PromptPage(_) | Change::PromptText(_))
        ) {
            self.supersede_pending_request();
        }
        self.deferred_prompt_read = None;
        self.generation = self.generation.wrapping_add(1);
        self.message = None;
    }

    fn move_inspector_tab(&mut self, sender: &mpsc::Sender<WorkspaceRequest>, forward: bool) {
        let current = self.inspector_tab();
        let next = if forward {
            current.next()
        } else {
            current.previous()
        };
        self.select_inspector_tab(sender, next);
    }

    fn select_inspector_tab(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        next: inspector::Tab,
    ) {
        let Some((session, current)) = self.inspector_session() else {
            return;
        };
        if next == self.inspector_tab()
            && (self.prompt_nav.is_some() || self.pending.is_some() || next.view() == Some(current))
        {
            return;
        }
        if next == inspector::Tab::Prompts {
            if self.prompt_nav.is_none() {
                self.show_prompts(sender, WorkAnchor::from(session), false);
            }
            return;
        }
        let session = session.clone();
        self.close_prompts();
        self.message = None;
        match next.view() {
            Some(view) if view != current => {
                // Reuse sections projected from this pinned page when possible.
                // MCP and moves off an older page use a fresh read.
                let cached = self.history.last().and_then(|history| {
                    if history.page.review_before.is_none() && history.newer.is_empty() {
                        history
                            .page
                            .inspector_panes
                            .iter()
                            .find(|(mode, _)| *mode == view)
                            .and_then(|(_, id)| {
                                let index = history
                                    .page
                                    .ui
                                    .panes
                                    .iter()
                                    .position(|pane| pane.id.as_ref() == Some(id))?;
                                let restored = history.page.ui.pane_position_saved(id);
                                Some((index, restored))
                            })
                    } else {
                        None
                    }
                });
                if let Some((index, restored)) = cached {
                    self.begin_navigation_change();
                    self.drop_conversation_cache(None);
                    let history = self.history.last_mut().expect("inspector history exists");
                    history.page.ui.select_pane(index);
                    if view == SessionView::Activity && !restored {
                        history.page.ui.select_latest_action();
                    }
                    history.selection = HistorySelection::Session(session, view);
                    return;
                }
                self.select_session_mode(sender, session, view);
            }
            _ => {
                self.cancel_foreground_read();
            }
        }
    }

    fn open_inspector_activity(&mut self, sender: &mpsc::Sender<WorkspaceRequest>) {
        self.open_inspector_view(sender, SessionView::Activity);
    }

    fn open_inspector_changes(&mut self, sender: &mpsc::Sender<WorkspaceRequest>) {
        self.open_inspector_view(sender, SessionView::Changes);
    }

    fn open_inspector_view(&mut self, sender: &mpsc::Sender<WorkspaceRequest>, view: SessionView) {
        let Some(session) = self.selected_session().cloned() else {
            return;
        };
        self.close_prompts();
        self.select_session_mode(sender, session, view);
    }

    fn open_inspector_usage(&mut self, sender: &mpsc::Sender<WorkspaceRequest>) {
        let Some((session, _)) = self.inspector_session() else {
            return;
        };
        self.open(
            sender,
            HistorySelection::Session(session.clone(), SessionView::Usage),
        );
    }

    fn open_inspector_metrics(&mut self, sender: &mpsc::Sender<WorkspaceRequest>) {
        let Some((session, _)) = self.inspector_session() else {
            return;
        };
        self.open(
            sender,
            HistorySelection::Session(session.clone(), SessionView::Metrics),
        );
    }

    fn open_overview_action(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        action: OverviewAction,
    ) {
        let Some(view) = self.history.last() else {
            return;
        };
        let HistorySelection::Session(session, SessionView::Overview) = &view.selection else {
            return;
        };
        let target = &action.target;
        let same_scope = session.harness_id == target.source_id
            && session.session_id == target.session_id
            && session.worker_id == target.worker_id;
        if !same_scope || !target.matches_snapshot(view.page.snapshot_id) {
            self.message = Some(
                "That evidence no longer matches this recorded page · stayed on Overview".into(),
            );
            return;
        }
        let found = view
            .page
            .ui
            .evidence
            .values()
            .filter(|table| table.is_work_log())
            .any(|table| {
                table
                    .work_log
                    .iter()
                    .any(|entry| crate::work_log_target_match_rank(entry, target).is_some())
            });
        if !found {
            self.message =
                Some("Selected evidence is not on this recorded page · stayed on Overview".into());
            return;
        }
        let session = session.clone();
        self.close_prompts();
        self.begin_navigation_change();
        self.drop_conversation_cache(None);
        self.message = action.local_reason.map(str::to_owned);
        self.pending_overview_jump = Some(target.clone());
        let selection = HistorySelection::Session(session, SessionView::Activity);
        self.request(
            sender,
            self.history_request(selection.clone(), None),
            Change::Open(selection),
        );
    }

    fn inspector_key(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        key: event::KeyEvent,
        focus: keymap::Focus,
    ) -> bool {
        if self.inspector_session().is_none() || focus == keymap::Focus::HistorySearch {
            return false;
        }
        let control_arrow = key.modifiers == KeyModifiers::CONTROL
            && matches!(key.code, KeyCode::Left | KeyCode::Right);
        let code = keymap::plain(key).unwrap_or(KeyCode::Null);
        if control_arrow {
            self.move_inspector_tab(sender, key.code == KeyCode::Right);
            return true;
        }
        if focus == keymap::Focus::EvidenceInspection {
            return false;
        }
        match code {
            KeyCode::Char('#') if self.inspector_tab() == inspector::Tab::Details => {
                if self.pending.is_some() {
                    return true;
                }
                let page = &mut self.history.last_mut().expect("active inspector").page;
                let Some(alternate) = &mut page.session_references else {
                    return false;
                };
                let ui = &mut page.ui;
                let Some(pane) = ui.panes.get_mut(ui.selected) else {
                    return false;
                };
                std::mem::swap(&mut pane.rows, alternate);
                page.showing_session_references = !page.showing_session_references;
                ui.wrapped_pane = None;
                ui.select_pane(ui.selected);
            }
            KeyCode::Tab | KeyCode::Right => self.move_inspector_tab(sender, true),
            KeyCode::BackTab | KeyCode::Left => self.move_inspector_tab(sender, false),
            KeyCode::Char('m') => {
                self.move_inspector_tab(sender, true);
            }
            KeyCode::Enter if self.inspector_tab() == inspector::Tab::Overview => {
                let action = self
                    .history
                    .last()
                    .and_then(|view| view.page.overview_action.clone());
                let Some(action) = action else {
                    return false;
                };
                self.open_overview_action(sender, action);
            }
            KeyCode::Char('r') if self.inspector_tab() == inspector::Tab::Overview => {
                let Some(entry) = self.current_reply_entry() else {
                    return false;
                };
                self.open_reply(sender, entry);
            }
            KeyCode::Char('a') if self.inspector_tab() == inspector::Tab::Overview => {
                let Some(access) = self.current_overview_access() else {
                    return false;
                };
                self.assistant_access.open_review(access);
            }
            KeyCode::Char('s' | 'A') => self.open_inspector_activity(sender),
            KeyCode::Char('u') => self.open_inspector_usage(sender),
            KeyCode::Char('c') => self.open_inspector_changes(sender),
            KeyCode::Char('K') => self.open_inspector_metrics(sender),
            _ => return false,
        }
        true
    }

    fn open_primary_session_view(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        view: SessionView,
        label: &str,
    ) -> bool {
        let Some(session) = self.selected_session().cloned() else {
            self.message = Some("Select an exact session first".into());
            return false;
        };
        if self.inspector_session().is_some_and(|(row, current)| {
            session_key(row) == session_key(&session) && current == view
        }) {
            self.message = Some(format!("Already showing {label} for this session"));
            return false;
        }
        self.message = None;
        self.select_session_mode(sender, session, view);
        false
    }

    fn toggle_pause(&mut self) {
        self.agents.paused = !self.agents.paused;
        if self.agents.paused {
            self.roster_refresh = None;
            self.enriching_roster = None;
        }
        self.message = Some(
            if self.agents.paused {
                "Auto-refresh paused"
            } else {
                "Auto-refresh resumed"
            }
            .into(),
        );
    }

    fn reveal(&mut self, sender: &mpsc::Sender<WorkspaceRequest>, entry: PromptEntry) {
        let (delivery, receiver) = prompt_channel(PromptKind::User);
        self.request(
            sender,
            WorkspaceRequest::Work(WorkCommand::RevealPrompt(Box::new(entry), delivery)),
            Change::Work(None),
        );
        self.prompt_receiver = Some(receiver);
    }

    /// Routes one key to the prompt navigator. The navigator stores only
    /// identifiers and accepts text for the exact selected request.
    fn prompt_nav_key(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        key: event::KeyEvent,
    ) -> bool {
        let code = keymap::plain(key).unwrap_or(KeyCode::Null);
        let Some(nav) = &mut self.prompt_nav else {
            return false;
        };
        match nav.key(code) {
            prompt::PromptInput::Ignored | prompt::PromptInput::Handled => true,
            prompt::PromptInput::NoRequests => {
                self.message = Some(nav.status_line());
                true
            }
            prompt::PromptInput::ReaderClosed => {
                self.deferred_prompt_read = None;
                if matches!(self.pending, Some(Change::PromptText(_))) {
                    self.generation = self.generation.wrapping_add(1);
                    self.supersede_pending_request();
                }
                true
            }
            prompt::PromptInput::Back => {
                self.close_prompts();
                true
            }
            prompt::PromptInput::LoadEarlier => {
                self.load_prompt_page(sender, true);
                true
            }
            prompt::PromptInput::Retry => {
                self.load_prompt_page(sender, false);
                true
            }
            prompt::PromptInput::MainSession(anchor) => {
                let exists = self.agents.catalog.as_ref().is_some_and(|catalog| {
                    catalog.sessions.iter().any(|row| {
                        row.harness_id == anchor.source && row.session_id == anchor.session
                    })
                });
                if !exists {
                    if let Some(nav) = &mut self.prompt_nav {
                        nav.unavailable(
                            "The verified main session is no longer in this roster page",
                        );
                    }
                    return true;
                }
                self.open_prompts(sender, anchor);
                true
            }
            prompt::PromptInput::Read { entry, epoch, .. } => {
                self.deferred_prompt_read = Some((entry, epoch));
                self.start_deferred_prompt_read(sender);
                true
            }
        }
    }

    fn accept_prompt_page(
        &mut self,
        token: u64,
        page: crate::workbench::PromptHistoryPage,
        open_selected: bool,
    ) {
        use crate::workbench::PromptAvailability;
        let mut read = None;
        let Some(nav) = &mut self.prompt_nav else {
            return;
        };
        let scope = nav.scope();
        if page.anchor.source != scope.source
            || page.anchor.session != scope.session
            || page.anchor.worker != scope.worker
            || page.anchor.turn != scope.turn
        {
            nav.out_of_scope("The prompt page returned a different scope");
            return;
        }
        match page.availability {
            PromptAvailability::Available => {
                nav.set_capture(prompt::PromptCapture::Enabled);
                let accepted = nav.accept_page(
                    token,
                    page.entries
                        .iter()
                        .map(prompt::PromptRequest::from)
                        .collect(),
                    prompt::PromptPageMeta {
                        retained_cap: Some(page.retained_cap),
                        earlier_available: page.older.is_some(),
                        limited: page.limited,
                    },
                );
                if accepted {
                    self.prompt_cursor = page.older;
                    if open_selected || nav.focus() == prompt::PromptFocus::Reader {
                        read = nav.open_selected_if_needed();
                    }
                }
            }
            PromptAvailability::MissingIdentity => nav.missing_identity(),
            PromptAvailability::Denied(reason) => nav.deny(reason),
            PromptAvailability::Unavailable(reason) => nav.unavailable(reason),
            PromptAvailability::Stale(reason) => nav.stale(reason),
        }
        if read.is_some() {
            self.deferred_prompt_read = read;
        }
        self.message = None;
    }

    fn start_deferred_prompt_read(&mut self, sender: &mpsc::Sender<WorkspaceRequest>) {
        if self.pending.is_some() && self.foreground_read.is_none() {
            return;
        }
        let Some((entry, epoch)) = self.deferred_prompt_read.take() else {
            return;
        };
        if !self
            .prompt_nav
            .as_ref()
            .is_some_and(|nav| nav.pending_entry(epoch, &entry))
        {
            return;
        }
        let (delivery, receiver) = prompt_channel(PromptKind::User);
        self.request(
            sender,
            WorkspaceRequest::Work(WorkCommand::RevealPrompt(Box::new(entry.clone()), delivery)),
            Change::PromptText(Box::new((entry, epoch, receiver))),
        );
    }

    fn finish_prompt_text(
        &mut self,
        (entry, epoch, receiver): (PromptEntry, u64, PromptReceiver),
        result: Result<WorkspaceResponse, String>,
    ) {
        let Some(nav) = &mut self.prompt_nav else {
            return;
        };
        if !nav.pending_entry(epoch, &entry) {
            return;
        }
        let text = result.and_then(|response| {
            if !matches!(response, WorkspaceResponse::Work(WorkResult::Status(_))) {
                return Err("Prompt reader returned an unexpected response".into());
            }
            let bytes = receiver
                .frames
                .try_recv()
                .map_err(|_| "Prompt text is unavailable")?;
            serde_json::from_slice::<String>(&bytes)
                .map_err(|_| "Invalid prompt text delivery".into())
        });
        match text {
            Ok(text) => {
                nav.accept_reader(
                    epoch,
                    (entry.event_id, entry.revision),
                    text,
                    receiver,
                    Instant::now(),
                );
            }
            Err(reason) => nav.fail_read(reason),
        }
    }

    fn load_prompt_page(&mut self, sender: &mpsc::Sender<WorkspaceRequest>, older: bool) {
        if self
            .pending
            .as_ref()
            .is_some_and(Change::supersedable_by_navigation)
        {
            self.generation = self.generation.wrapping_add(1);
            self.supersede_pending_request();
        }
        if self.pending.is_some() {
            return;
        }
        let Some(nav) = &mut self.prompt_nav else {
            return;
        };
        let before = if older {
            self.prompt_cursor.clone()
        } else {
            self.prompt_retry_cursor.clone()
        };
        let token = if before.is_some() {
            let Some(token) = nav.begin_older() else {
                return;
            };
            token
        } else {
            nav.begin_retry()
        };
        let scope = nav.scope();
        let anchor = WorkAnchor {
            source: scope.source.clone(),
            session: scope.session.clone(),
            worker: scope.worker.clone(),
            turn: scope.turn.clone(),
        };
        self.prompt_retry_cursor = before.clone();
        self.request(
            sender,
            WorkspaceRequest::Work(WorkCommand::PromptPage { anchor, before }),
            Change::PromptPage(token),
        );
    }

    /// Accept one delivered prompt frame only for the exact selected reply
    /// identity. A late authorized body after selection or permission change
    /// is dropped without opening the reader or retaining its text.
    fn poll_prompt_delivery(&mut self) -> bool {
        let Some(receiver) = &self.prompt_receiver else {
            return false;
        };
        let Ok(bytes) = receiver.frames.try_recv() else {
            return false;
        };
        let receiver = self
            .prompt_receiver
            .take()
            .expect("prompt delivery arrived");
        if receiver.kind == PromptKind::AgentReply {
            let current = self.current_reply_entry();
            if self.pending_reply.as_ref().is_none()
                || current.as_ref() != self.pending_reply.as_ref()
            {
                self.pending_reply = None;
                self.clear_conversation_ui();
                self.conversation = None;
                self.conversation_key = None;
                self.conversation_refresh_after = Instant::now();
                self.message = Some("Discarded a late reply for a previous selection".into());
                return true;
            }
        }
        if let Ok(text) = serde_json::from_slice::<String>(&bytes) {
            self.prompt = Some(PromptScreen::new(text, receiver, Instant::now()));
        } else {
            self.message = Some("Invalid private content delivery".into());
            self.pending_reply = None;
        }
        true
    }

    fn dismiss_prompt(&mut self) -> bool {
        self.pending_reply = None;
        let Some(mut prompt) = self.prompt.take() else {
            return false;
        };
        self.redact_then_acknowledge = prompt.acknowledge.take();
        true
    }

    fn expire_prompt(&mut self, now: Instant) -> bool {
        self.prompt
            .as_ref()
            .is_some_and(|prompt| prompt.expired(now))
            && self.dismiss_prompt()
    }

    fn private_display_gate(&self) -> Option<Arc<Mutex<bool>>> {
        self.prompt
            .as_ref()
            .or_else(|| self.prompt_nav.as_ref().and_then(|nav| nav.reader_ref()))
            .filter(|reader| reader.acknowledge.is_some())
            .map(|reader| Arc::clone(&reader.active))
    }

    fn enforce_private_display_gate(&mut self, authorized: bool) {
        if !authorized {
            self.dismiss_prompt();
            self.redact_prompt_nav(true);
            self.message = Some("Content authorization expired before display".into());
        }
    }

    fn redact_prompt_nav(&mut self, close: bool) -> bool {
        let Some(nav) = &mut self.prompt_nav else {
            return false;
        };
        let reader = if close {
            nav.close_reader()
        } else {
            // Do not invalidate a pending read when no body is present.
            if !nav.reader_open() {
                return false;
            }
            nav.take_reader()
        };
        if let Some(mut reader) = reader {
            self.redact_then_acknowledge = reader.acknowledge.take();
            true
        } else {
            false
        }
    }

    fn acknowledge_redaction(&mut self) {
        if let Some(acknowledge) = self.redact_then_acknowledge.take() {
            let _ = acknowledge.send(());
        }
    }

    fn metadata_filter_key(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        key: KeyCode,
    ) -> bool {
        if self.prompt.is_some()
            || self.investigation.is_some()
            || self.view_io.form.is_some()
            || self.pending.is_some()
        {
            return false;
        }
        if let Some(work) = &mut self.work {
            return work.host_filter_key(key);
        }
        let Some(view) = self.history.last_mut() else {
            return false;
        };
        if view.page.ui.help
            || view.page.turn_picker.is_some()
            || view.page.operation_picker.is_some()
            || view.page.evaluation_picker.is_some()
            || view.page.trace_picker.is_some()
        {
            return false;
        }
        if key == KeyCode::Char('F') && view.page.ui.activity_requests_available() {
            if let Some(enabled) = view.page.ui.toggle_activity_requests() {
                self.message = Some(if enabled {
                    "Activity filter · Agent requests only".into()
                } else {
                    "Activity filter · All recorded events".into()
                });
            }
            return true;
        }
        // Developer work-log controls. These never fire while the `/`
        // draft owns text (work_log_available checks editing state).
        if view.page.ui.work_log_available() {
            if key == KeyCode::Esc && view.page.ui.clear_work_log_filter().is_some() {
                self.message = Some("Work log · All · loaded actions only".into());
                return true;
            }
            match key {
                KeyCode::Char('f') => {
                    if let Some(filter) = view.page.ui.cycle_work_log_filter() {
                        self.message = Some(format!(
                            "Work log · {} · loaded actions only",
                            filter.label()
                        ));
                    }
                    return true;
                }
                KeyCode::Char('#') => {
                    if let Some(shown) = view.page.ui.toggle_work_log_references() {
                        self.message = Some(format!(
                            "Work log references {}",
                            if shown { "shown" } else { "hidden" }
                        ));
                    }
                    return true;
                }
                KeyCode::Char('W') => {
                    if let Some(status) = view.page.ui.cycle_work_log_worker() {
                        self.message = Some(status);
                    }
                    return true;
                }
                _ => {}
            }
        }
        if key == KeyCode::Char('#')
            && let Some(shown) = view.page.ui.toggle_references()
        {
            self.message = Some(format!(
                "References {}",
                if shown { "shown" } else { "hidden" }
            ));
            return true;
        }
        if let Some(analytics::HistoryAnalytics::Metrics(browser)) = view.active_analytics_mut()
            && (key == KeyCode::Char('/') || browser.editing_filter())
        {
            let input = browser.filter_key(key, false);
            return self.handle_metric_input(sender, input, false);
        }
        if let Some(browser) = view.page.active_findings()
            && (key == KeyCode::Char('/') || browser.editing_filter())
        {
            return browser.key(key, &self.agents.catalog_labels);
        }
        if let Some(table) = view.page.operation_table.active(&view.page.ui)
            && (key == KeyCode::Char('/') || table.editing_filter())
        {
            let scope = match &view.selection {
                HistorySelection::All(_) => Some(McpSearchScope::All),
                HistorySelection::Session(row, _) => row
                    .worker_id
                    .is_none()
                    .then(|| McpSearchScope::Session(Box::new(row.clone()))),
                HistorySelection::Turn(row) => Some(McpSearchScope::Turn(Box::new(row.clone()))),
                HistorySelection::TurnReview(row) => Some(McpSearchScope::Turn(row.clone())),
                HistorySelection::McpSearch { scope, .. } => Some(scope.clone()),
                HistorySelection::McpTraces { .. }
                | HistorySelection::ReviewEdits(_)
                | HistorySelection::PermissionTimeline(_)
                | HistorySelection::PermissionEvent(_) => None,
            };
            let Some(scope) = scope else {
                return table.key(key);
            };
            match table.search_key(key) {
                operation_table::SearchInput::Unhandled => return false,
                operation_table::SearchInput::Handled => return true,
                operation_table::SearchInput::Submit(query) => {
                    let snapshot_id = view.page.snapshot_id;
                    if query.is_empty() {
                        if matches!(view.selection, HistorySelection::McpSearch { .. }) {
                            self.history.pop();
                            self.generation = self.generation.wrapping_add(1);
                            self.message = None;
                        }
                    } else {
                        self.open(
                            sender,
                            HistorySelection::McpSearch {
                                scope,
                                query,
                                snapshot_id,
                            },
                        );
                    }
                    return true;
                }
            }
        }
        if key == KeyCode::Char('/') || view.page.ui.evidence_filter_editing() {
            return view.page.ui.evidence_filter_key(key);
        }
        false
    }

    fn key(&mut self, sender: &mpsc::Sender<WorkspaceRequest>, key: event::KeyEvent) -> bool {
        let quit = self.dispatch_key(sender, key);
        self.reconcile_reads();
        quit
    }

    fn open_inspect_picker(&mut self) {
        let inline_prompt_supports_picker = self
            .prompt_nav
            .as_ref()
            .is_none_or(|nav| nav.focus() == prompt::PromptFocus::Navigator && !nav.chooser_open());
        if self.prompt.is_none()
            && !self.help.is_open()
            && !self.palette.is_open()
            && !self.inspect_picker.is_open()
            && inline_prompt_supports_picker
        {
            let in_session = self.inspector_session().is_some()
                || matches!(
                    self.history.last().map(|view| &view.selection),
                    Some(HistorySelection::Session(_, _))
                );
            self.inspect_picker.open_for(in_session);
        }
    }

    fn inspect_picker_key(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        key: event::KeyEvent,
    ) -> bool {
        match self.inspect_picker.key(key) {
            navigation::PickerOutcome::None | navigation::PickerOutcome::Close => false,
            navigation::PickerOutcome::Help => {
                self.open_help();
                false
            }
            navigation::PickerOutcome::Open(destination) => {
                self.switch_view(sender, destination);
                false
            }
            navigation::PickerOutcome::OpenSession(view) => {
                if let Some(session) = self.selected_session().cloned() {
                    self.select_session_mode(sender, session, view);
                }
                false
            }
        }
    }

    fn dispatch_key(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        key: event::KeyEvent,
    ) -> bool {
        if keymap::plain(key) == Some(KeyCode::Char('C'))
            && self.history.last().is_some_and(|view| {
                matches!(
                    view.selection,
                    HistorySelection::All(WorkspaceView::Activity)
                )
            })
            && !self.help.is_open()
            && !self.palette.is_open()
            && self.focus() == keymap::Focus::HistoryTable
            && self
                .backfill
                .is_some_and(|progress| progress.state == BackfillState::Running)
        {
            self.cancel_backfill = true;
            return false;
        }
        if keymap::interrupt(key) {
            if self.focus().prompt_reader() || self.help.is_open() || self.palette.is_open() {
                return true;
            }
            // Public evidence focus copies; editors and private content keep
            // the terminal interrupt meaning. Help documents this split.
            if self.focus().copyable()
                && self
                    .view_io_key(sender, plain_key('c'))
                    .is_some_and(|quit| !quit)
            {
                return false;
            }
            return true;
        }
        if self.assistant_access.is_open() {
            match self
                .assistant_access
                .key(keymap::plain(key).unwrap_or(KeyCode::Null))
            {
                assistant_access::AccessKey::None => {}
                assistant_access::AccessKey::Close => {
                    self.assistant_access.close();
                }
                assistant_access::AccessKey::Request { action, access } => {
                    self.assistant_access.close();
                    self.request_assistant_access(
                        sender,
                        access.source_id,
                        action == assistant_access::AccessAction::Approve,
                    );
                }
            }
            return false;
        }
        if self.help.is_open() {
            let outcome = self.help.key(key);
            return self.prompt.is_none() && outcome == help::HelpOutcome::Quit;
        }
        if self.palette.is_open() {
            return match self.palette.key(key) {
                palette::Outcome::Open => false,
                palette::Outcome::Help => {
                    self.open_help();
                    false
                }
                palette::Outcome::Cancel => {
                    self.message = None;
                    false
                }
                palette::Outcome::Run(id) => self.run_action(sender, &id),
            };
        }
        // The Inspect picker is a modal over inline prompts too: its search,
        // focus cycle and Escape precede navigator sections and the reader.
        if self.inspect_picker.is_open() {
            return self.inspect_picker_key(sender, key);
        }
        if self.candidate_home
            && (self.home.active || self.privacy.details_open())
            && self.privacy.handle_key(key)
        {
            return false;
        }
        // An inline prompt search draft owns text before home/global shortcuts
        // but yields to an already-open modal overlay above it.
        if self.prompt.is_none()
            && self
                .prompt_nav
                .as_ref()
                .is_some_and(|nav| nav.search_editing())
        {
            if key.code == KeyCode::F(1) {
                self.open_help();
                return false;
            }
            self.prompt_nav_key(sender, key);
            return false;
        }
        // Explicit shell navigation must remain available while an inline
        // prompt is loading or displayed. Navigation closes the reader and
        // cancels its pending delivery before changing the section/view.
        if self.prompt.is_none()
            && !self.help.is_open()
            && !self.palette.is_open()
            && self
                .prompt_nav
                .as_ref()
                .is_some_and(|nav| !nav.chooser_open())
        {
            let code = keymap::plain(key).unwrap_or(KeyCode::Null);
            if self.inspector_session().is_some() {
                if matches!(code, KeyCode::Tab | KeyCode::BackTab) {
                    self.move_inspector_tab(sender, code == KeyCode::Tab);
                    return false;
                }
                if key.modifiers == KeyModifiers::CONTROL
                    && matches!(key.code, KeyCode::Left | KeyCode::Right)
                {
                    self.move_inspector_tab(sender, key.code == KeyCode::Right);
                    return false;
                }
            }
            if let Some(destination) = keymap::destination(code) {
                self.switch_view(sender, destination);
                return false;
            }
        }
        if self.home.active
            && self.history.is_empty()
            && self.work.is_none()
            && self.prompt.is_none()
            && self.decision_home.is_some()
        {
            let code = keymap::plain(key).unwrap_or(KeyCode::Null);
            if code == KeyCode::Char('q') {
                return true;
            }
            if self.decision_review.is_some() {
                let text_entry = self.focus().text_entry();
                let event = self
                    .decision_review
                    .as_mut()
                    .expect("decision review checked")
                    .handle_key_event(key, text_entry);
                match event {
                    evidence_inbox::decision_review::DecisionReviewEvent::None => {}
                    evidence_inbox::decision_review::DecisionReviewEvent::ReturnToOrigin {
                        ..
                    } => {
                        self.decision_review = None;
                        if let Some(presenter) = self.decision_home.as_mut() {
                            presenter.restore_origin();
                        }
                        self.message = None;
                    }
                    evidence_inbox::decision_review::DecisionReviewEvent::Activate(action) => {
                        self.activate_decision_review(sender, action);
                    }
                }
                return false;
            }
            if self
                .decision_visits
                .as_ref()
                .is_some_and(|visits| visits.view == decision_visits::VisitView::Detail)
            {
                let event = self
                    .decision_visits
                    .as_mut()
                    .expect("visit detail checked")
                    .handle_key(code);
                self.handle_visit_event(sender, event);
                return false;
            }
            let candidate_key = matches!(
                code,
                KeyCode::Esc
                    | KeyCode::Enter
                    | KeyCode::Up
                    | KeyCode::Down
                    | KeyCode::Home
                    | KeyCode::End
                    | KeyCode::PageUp
                    | KeyCode::PageDown
                    | KeyCode::Tab
                    | KeyCode::BackTab
                    | KeyCode::Char(
                        'j' | 'k' | 'f' | '0'
                            ..='4' | '#' | 'r' | 'R' | 'm' | 'M' | 'u' | 'U' | 'w' | 'W'
                    )
            );
            if candidate_key {
                self.decision_selection_touched = true;
                if matches!(code, KeyCode::Char('r' | 'R')) {
                    self.manual_decision_refresh_notice = true;
                    self.refresh_coordinator.note_manual_refresh();
                    return false;
                }
                if matches!(code, KeyCode::Char('m' | 'M' | 'u' | 'U' | 'w' | 'W'))
                    && let Some(visits) = self.decision_visits.as_mut()
                {
                    let event = if matches!(code, KeyCode::Char('w' | 'W'))
                        && visits.view == decision_visits::VisitView::Compact
                    {
                        visits.handle_key(KeyCode::Enter)
                    } else {
                        visits.handle_key(code)
                    };
                    self.handle_visit_event(sender, event);
                    return false;
                }
                if code == KeyCode::Enter {
                    let selected_id = self.decision_home.as_ref().and_then(|presenter| {
                        presenter.selected_row().map(|row| row.candidate_id.clone())
                    });
                    if let Some(input) = selected_id
                        .as_ref()
                        .and_then(|id| self.decision_reviews.get(id).cloned())
                    {
                        let opened = {
                            let presenter =
                                self.decision_home.as_mut().expect("decision home checked");
                            evidence_inbox::decision_review::DecisionReviewState::open_from_navigation(
                                presenter.navigation_mut(),
                                input,
                            )
                        };
                        if let Some(review) = opened {
                            self.decision_review = Some(review);
                            self.message = None;
                            return false;
                        }
                    }
                }
                let text_entry = self.focus().text_entry();
                let event = self
                    .decision_home
                    .as_mut()
                    .expect("decision home checked")
                    .handle_key_event(key, text_entry);
                match event {
                    evidence_inbox::InboxEvent::None
                    | evidence_inbox::InboxEvent::OpenInspector
                    | evidence_inbox::InboxEvent::Back => {}
                    evidence_inbox::InboxEvent::Exit => {
                        self.decision_home = None;
                        self.decision_health = None;
                        self.decision_visits = None;
                        self.decision_reviews.clear();
                        self.decision_review = None;
                        self.home.active = false;
                        self.navigate(sender, Destination::Agents);
                    }
                    evidence_inbox::InboxEvent::Activate(request) => {
                        self.activate_decision_home(sender, *request);
                    }
                }
                return false;
            }
        }
        if self.home.active
            && self.history.is_empty()
            && self.work.is_none()
            && self.prompt.is_none()
            && self.inbox_state.is_some()
        {
            let code = keymap::plain(key).unwrap_or(KeyCode::Null);
            if code == KeyCode::Char('q') {
                return true;
            }
            let inbox_key = matches!(
                code,
                KeyCode::Esc
                    | KeyCode::Enter
                    | KeyCode::Up
                    | KeyCode::Down
                    | KeyCode::Home
                    | KeyCode::End
                    | KeyCode::PageUp
                    | KeyCode::PageDown
                    | KeyCode::Char('j' | 'k' | 'f' | '0' | '1' | '2' | '3' | '4' | '#' | 'r')
            );
            if inbox_key {
                if code == KeyCode::Char('r') {
                    self.request(
                        sender,
                        WorkspaceRequest::EvidenceInbox,
                        Change::EvidenceInbox,
                    );
                    return false;
                }
                let event = self
                    .inbox_state
                    .as_mut()
                    .expect("inbox state checked")
                    .handle_key(code);
                match event {
                    evidence_inbox::InboxEvent::None
                    | evidence_inbox::InboxEvent::OpenInspector
                    | evidence_inbox::InboxEvent::Back => {}
                    evidence_inbox::InboxEvent::Exit => {
                        self.inbox_state = None;
                        self.home.active = false;
                        self.navigate(sender, Destination::Agents);
                    }
                    evidence_inbox::InboxEvent::Activate(request) => {
                        self.activate_inbox(sender, *request);
                    }
                }
                return false;
            }
        }
        // Inline readers still own content keys before export and filtering,
        // just like the full-screen reader.
        if self
            .prompt_nav
            .as_ref()
            .is_some_and(|nav| nav.focus() == prompt::PromptFocus::Reader)
        {
            if keymap::plain(key) == Some(KeyCode::Char('q')) {
                return true;
            }
            self.prompt_nav_key(sender, key);
            return false;
        }
        let focus = self.focus();
        let colon_shortcut = key.code == KeyCode::Char(':')
            && (key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT);
        if (keymap::palette(key) || colon_shortcut) && !focus.text_entry() && !focus.chooser() {
            if self.prompt.is_none() {
                self.open_palette();
            }
            return false;
        }
        if keymap::is_help(key.code) && self.help_available(key) {
            self.open_help();
            return false;
        }
        let code = keymap::plain(key).unwrap_or(KeyCode::Null);
        if let Some(quit) = self.permission_key(sender, code) {
            return quit;
        }
        if code == KeyCode::Char(keymap::INSPECT_PICKER_KEY)
            && self.prompt.is_none()
            && !self.help.is_open()
            && !self.palette.is_open()
            && !self.inspect_picker.is_open()
            && self.investigation.is_none()
            && self.request_detail.is_none()
            && !self.work.as_ref().is_some_and(Workbench::editing)
            && !focus.text_entry()
            && !focus.chooser()
        {
            self.open_inspect_picker();
            return false;
        }
        if let Some(detail) = self
            .request_detail
            .as_mut()
            .filter(|detail| detail.depth == self.history.len())
        {
            match code {
                KeyCode::Esc => self.close_request(),
                KeyCode::Char('l') => self.request_handoff(sender, RequestHandoff::Locate),
                KeyCode::Char('c') => self.request_handoff(sender, RequestHandoff::Copy),
                KeyCode::Char('p') if self.pending.is_none() => {
                    let request = detail.request.clone();
                    if let Some(parent) = self.request_parent(&request).cloned() {
                        self.open(
                            sender,
                            HistorySelection::Session(parent, SessionView::Overview),
                        );
                    }
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    detail.scroll = detail.scroll.saturating_add(1)
                }
                KeyCode::Up | KeyCode::Char('k') => detail.scroll = detail.scroll.saturating_sub(1),
                KeyCode::Home => detail.scroll = 0,
                _ => {
                    if let Some(destination) = keymap::destination(code) {
                        self.switch_view(sender, destination);
                    }
                }
            }
            return code == KeyCode::Char('q');
        }
        if self.prompt.is_none() && self.prompt_nav.is_some() {
            if code == KeyCode::Char('q') {
                return true;
            }
            self.prompt_nav_key(sender, key);
            return false;
        }
        if self.prompt.is_none()
            && let Some(Change::FindingSource { cancelled }) = &mut self.pending
        {
            if code == KeyCode::Esc {
                *cancelled = true;
                self.prompt_receiver = None;
                self.message = None;
            }
            return code == KeyCode::Char('q');
        }
        if self.metadata_filter_key(sender, code) {
            return false;
        }
        if !self.suppress_registry
            && self.prompt.is_none()
            && self.prompt_nav.is_none()
            && self.investigation.is_none()
            && self.work.is_none()
            && self.request_detail.is_none()
            && self.view_io.form.is_none()
            && self.view_io.review_form.is_none()
            && !focus.text_entry()
            && !focus.chooser()
            && !focus.prompt_reader()
            && !matches!(
                focus,
                keymap::Focus::EvidenceInspection
                    | keymap::Focus::HistoryChooser
                    | keymap::Focus::ExportForm
                    | keymap::Focus::WorkbenchEditor
            )
            && let Some(result) = self.registered_action_key(sender, key)
        {
            return result;
        }
        if let Some(quit) = self.review_io_key(sender, key) {
            return quit;
        }
        if self.investigation.is_none()
            && let Some(quit) = self.view_io_key(sender, key)
        {
            return quit;
        }
        if let Some(prompt) = &mut self.prompt {
            match code {
                KeyCode::Esc => {
                    self.dismiss_prompt();
                    self.message = None;
                }
                KeyCode::Char('q') => return true,
                _ => prompt.key(code),
            }
            return false;
        }
        if let Some(investigation) = &mut self.investigation {
            match investigation.key(key, self.pending.is_some()) {
                InvestigationInput::Close => self.close_investigation(),
                InvestigationInput::Read(request) => self.read_investigation(sender, request),
                InvestigationInput::Turns(command) => {
                    self.read_investigation_turns(sender, *command);
                }
                InvestigationInput::Reveal {
                    reference,
                    history_identity,
                } => {
                    let (delivery, receiver) = prompt_channel(PromptKind::Investigation);
                    self.request(
                        sender,
                        WorkspaceRequest::Work(WorkCommand::RevealInvestigation {
                            reference,
                            history_identity,
                            delivery,
                        }),
                        Change::Investigation,
                    );
                    self.prompt_receiver = Some(receiver);
                }
                InvestigationInput::Edited => self.message = None,
                InvestigationInput::Handled => {}
            }
            return false;
        }
        if matches!(focus, keymap::Focus::Workbench)
            && let Some(destination) = keymap::destination(code)
        {
            self.switch_view(sender, destination);
            return false;
        }
        if let Some(work) = &mut self.work {
            if code == KeyCode::Char('q') && !work.editing() {
                return true;
            }
            if self.pending.is_some() && work.editing() {
                return false;
            }
            if code == KeyCode::Char('p') && work.workflow_refresh().is_some() && !work.editing() {
                self.toggle_pause();
                return false;
            }
            if code == KeyCode::Char('m')
                && self.pending.is_none()
                && self.prompt_receiver.is_none()
                && let Some(owner) = work.prompt_owner()
            {
                let session = match self.history.last().map(|view| &view.selection) {
                    Some(HistorySelection::Session(session, _)) => Some(session),
                    None => self.agents.current(),
                    _ => None,
                };
                if let Some(session) = session
                    .filter(|session| {
                        session.harness_id == owner.source && session.session_id == owner.session
                    })
                    .cloned()
                {
                    self.work = None;
                    self.generation = self.generation.wrapping_add(1);
                    self.select_session_mode(sender, session, SessionView::Activity);
                }
                return false;
            }
            if code == KeyCode::Null && !work.editing() {
                return false;
            }
            match work.key(key) {
                WorkInput::OpenRequest(request) if self.pending.is_none() => {
                    if let Some(caller) = self.work.take() {
                        self.open_request(
                            sender,
                            *request,
                            RequestCaller::Workflow(Box::new(caller)),
                        );
                    }
                }
                WorkInput::OpenRequest(_) => {}
                WorkInput::Reveal(entry) if self.pending.is_none() => self.reveal(sender, entry),
                WorkInput::Reveal(entry) if self.prompt_receiver.is_none() => {
                    self.queued_prompt = Some(entry)
                }
                WorkInput::Reveal(_) => {}
                WorkInput::RevealTelemetry(span) if self.pending.is_none() => {
                    let (delivery, receiver) = prompt_channel(PromptKind::Telemetry);
                    self.request(
                        sender,
                        WorkspaceRequest::Work(WorkCommand::RevealTelemetry(
                            Box::new(span),
                            delivery,
                        )),
                        Change::Work(None),
                    );
                    self.prompt_receiver = Some(receiver);
                }
                WorkInput::RevealTelemetry(_) => {}
                WorkInput::RevealEvaluation(detail) if self.pending.is_none() => {
                    let (delivery, receiver) = prompt_channel(PromptKind::Evaluation);
                    self.request(
                        sender,
                        WorkspaceRequest::Work(WorkCommand::RevealEvalDetail(
                            Box::new(detail),
                            delivery,
                        )),
                        Change::Work(None),
                    );
                    self.prompt_receiver = Some(receiver);
                }
                WorkInput::RevealEvaluation(_) => {}
                WorkInput::Copy(text) => {
                    self.queue_clipboard_copy(Some(&text), view_io::ClipboardSubject::Selection)
                }
                WorkInput::None => {}
                WorkInput::Back => {
                    self.discard_work_result = self.pending.as_ref().is_some_and(Change::is_work);
                    self.message = None;
                }
                WorkInput::Close => {
                    self.discard_work_result = self.pending.as_ref().is_some_and(Change::is_work);
                    self.prompt_receiver = None;
                    self.queued_prompt = None;
                    self.work = None;
                    self.generation = self.generation.wrapping_add(1);
                    self.message = None;
                }
                WorkInput::Command(WorkCommand::WorkflowResume(item)) => {
                    let expected = Box::new(item.clone());
                    self.request(
                        sender,
                        WorkspaceRequest::Work(WorkCommand::WorkflowResume(item)),
                        Change::WorkflowResume(expected),
                    );
                }
                WorkInput::Command(WorkCommand::RetryWorkflow {
                    authority,
                    key,
                    expected_revision,
                    expected_attempt,
                }) => {
                    self.request(
                        sender,
                        WorkspaceRequest::Work(WorkCommand::RetryWorkflow {
                            authority: authority.clone(),
                            key,
                            expected_revision,
                            expected_attempt,
                        }),
                        Change::WorkflowRetry {
                            authority,
                            key,
                            revision: expected_revision,
                            attempt: expected_attempt,
                        },
                    );
                }
                WorkInput::Command(command) => {
                    self.request(sender, WorkspaceRequest::Work(command), Change::Work(None))
                }
            }
            return false;
        }
        if self.prompt_nav.is_some() {
            let _ = self.prompt_nav_key(sender, key);
            return false;
        }
        if code == KeyCode::Esc && self.cancel_pending_reply() {
            return false;
        }
        if key.code == KeyCode::Char('f') && key.modifiers == KeyModifiers::CONTROL {
            self.open_investigation(sender, InvestigationKind::Failures);
            return false;
        }
        if self.history.is_empty() {
            return if self.home.active {
                self.home_key(sender, code)
            } else {
                self.agent_key(sender, key)
            };
        }
        if self.history.last().is_some_and(|view| {
            matches!(
                view.selection,
                HistorySelection::All(WorkspaceView::Overview)
            ) && !view.page.ui.help
        }) && self.overview_key(sender, code)
        {
            return false;
        }
        let view = self.history.last_mut().expect("history exists");
        if view.page.ui.help {
            return view.page.ui.handle_key(code);
        }
        if let Some(picker) = &mut view.page.evaluation_picker {
            let entries = &view.page.evaluation_traces;
            match code {
                KeyCode::Char('q') => return true,
                KeyCode::Esc => {
                    view.page.evaluation_picker = None;
                    self.discard_work_result = matches!(self.pending, Some(Change::Work(_)));
                    self.message = None;
                }
                KeyCode::Down | KeyCode::Char('j') if self.pending.is_none() => {
                    move_selection(picker, entries.len(), true);
                    self.message = None;
                }
                KeyCode::Up | KeyCode::Char('k') if self.pending.is_none() => {
                    move_selection(picker, entries.len(), false);
                    self.message = None;
                }
                KeyCode::Enter if self.pending.is_none() => {
                    if let Some(trace) = picker
                        .selected()
                        .and_then(|index| entries.get(index))
                        .cloned()
                    {
                        let request = EvaluationRead {
                            trace,
                            view: EvaluationView::Revisions { before: None },
                        };
                        self.request(
                            sender,
                            WorkspaceRequest::Work(WorkCommand::Evaluations(Box::new(request))),
                            Change::Work(None),
                        );
                    }
                }
                _ => {}
            }
            return false;
        }
        if let Some(picker) = &mut view.page.trace_picker {
            match code {
                KeyCode::Char('q') => return true,
                KeyCode::Esc => view.page.trace_picker = None,
                KeyCode::Down | KeyCode::Char('j') => {
                    move_selection(&mut picker.selection, picker.targets.len(), true);
                    self.message = None;
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    move_selection(&mut picker.selection, picker.targets.len(), false);
                    self.message = None;
                }
                KeyCode::Enter => {
                    let target = picker
                        .selection
                        .selected()
                        .and_then(|index| picker.targets.get(index))
                        .cloned();
                    let origin = picker.origin.clone();
                    view.page.trace_picker = None;
                    let result = target.map_or(Err("No linked span is selected"), |target| {
                        view.page.jump_to_trace_operation(&target, origin)
                    });
                    match result {
                        Ok(()) => self.message = None,
                        Err(message) => self.message = Some(message.into()),
                    }
                }
                _ => {}
            }
            return false;
        }
        if let Some((kind, picker)) = &mut view.page.operation_picker {
            let review = match &view.selection {
                HistorySelection::ReviewEdits(session) => Some(session),
                _ => None,
            };
            let kind = *kind;
            let entries = view
                .page
                .operation_details
                .iter()
                .filter(|entry| entry.kind == kind);
            match code {
                KeyCode::Char('q') => return true,
                KeyCode::Esc if review.is_some() => {
                    if self.pending.is_none() {
                        self.history.pop();
                        self.generation = self.generation.wrapping_add(1);
                    } else if self.pending.as_ref().is_some_and(Change::is_work) {
                        self.discard_work_result = true;
                        self.prompt_receiver = None;
                    }
                    self.message = None;
                }
                keymap::OLDER if review.is_some() && self.pending.is_none() => {
                    if let Some(before) = view.page.ui.older_cursor().cloned() {
                        let selection = view.selection.clone();
                        self.request(
                            sender,
                            self.history_request(selection, Some(before)),
                            Change::OlderHistory,
                        );
                    }
                }
                keymap::NEWER if review.is_some() && self.pending.is_none() => {
                    if let Some(newer) = view.newer.pop_back() {
                        view.page = newer;
                        self.message = None;
                    }
                }
                keymap::LATEST if review.is_some() && self.pending.is_none() => {
                    let selection = view.selection.clone();
                    self.request(
                        sender,
                        self.history_request(selection, None),
                        Change::LatestHistory,
                    );
                }
                KeyCode::Esc => {
                    view.page.operation_picker = None;
                    self.discard_work_result = matches!(self.pending, Some(Change::Work(_)));
                    self.prompt_receiver = None;
                    self.message = None;
                }
                KeyCode::Down | KeyCode::Char('j') if self.pending.is_none() => {
                    move_selection(picker, entries.count(), true);
                    self.message = None;
                }
                KeyCode::Up | KeyCode::Char('k') if self.pending.is_none() => {
                    move_selection(picker, entries.count(), false);
                    self.message = None;
                }
                KeyCode::Enter if self.pending.is_none() => {
                    if let Some(operation) = picker
                        .selected()
                        .and_then(|i| entries.clone().nth(i))
                        .cloned()
                    {
                        let prompt_kind = match kind {
                            OperationDetailKind::Mcp => PromptKind::Mcp,
                            OperationDetailKind::Edit => PromptKind::Edit,
                            OperationDetailKind::Command => PromptKind::Command,
                        };
                        let (delivery, receiver) = prompt_channel(prompt_kind);
                        let command = if let Some(session) = review {
                            if !view.page.review_edit_preview {
                                self.message =
                                    Some("Edit preview is unavailable from this reader".into());
                                return false;
                            }
                            let Some(identity) =
                                view.page.history_identity.as_ref().filter(|identity| {
                                    session.history_identity.as_ref() == Some(*identity)
                                })
                            else {
                                self.message =
                                    Some("Review history changed. Reopen Review.".into());
                                return false;
                            };
                            if view.page.snapshot_id != session.snapshot_id
                                || operation.source_id != session.harness_id
                                || operation.session_id != session.session_id
                            {
                                self.message =
                                    Some("Edit does not match this Review selection".into());
                                return false;
                            }
                            WorkCommand::RevealReviewEdit(
                                Box::new(ReviewEditSelection {
                                    operation,
                                    snapshot_id: view.page.snapshot_id,
                                    history_identity: identity.clone(),
                                }),
                                delivery,
                            )
                        } else {
                            WorkCommand::RevealOperation(operation, delivery)
                        };
                        self.request(sender, WorkspaceRequest::Work(command), Change::Work(None));
                        self.prompt_receiver = Some(receiver);
                    }
                }
                _ => {}
            }
            return false;
        }
        if let Some(picker) = &mut view.page.turn_picker {
            match code {
                KeyCode::Char('q') => return true,
                KeyCode::Esc => view.page.turn_picker = None,
                KeyCode::Down | KeyCode::Char('j') => {
                    move_selection(picker, view.page.turns.len(), true)
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    move_selection(picker, view.page.turns.len(), false)
                }
                KeyCode::Enter => {
                    if let Some(turn) = picker
                        .selected()
                        .and_then(|i| view.page.turns.get(i))
                        .cloned()
                    {
                        self.open(sender, HistorySelection::Turn(turn));
                    }
                }
                _ => {}
            }
            return false;
        }

        if self.review_controls_focused() {
            let focused = self
                .history
                .last()
                .is_some_and(|view| view.page.review_control.is_some());
            match code {
                KeyCode::Tab => {
                    self.move_review_control(true);
                    return false;
                }
                KeyCode::BackTab => {
                    self.move_review_control(false);
                    return false;
                }
                KeyCode::Enter | KeyCode::Char(' ') if focused => {
                    return self.activate_review_control(sender);
                }
                KeyCode::Esc if focused => {
                    if let Some(view) = self.history.last_mut() {
                        view.page.review_control = None;
                    }
                    self.message = Some("Review · Esc again returns one layer".into());
                    return false;
                }
                _ => {}
            }
        }

        if self.inspector_key(sender, key, focus) {
            return false;
        }

        if self.analytics_key(sender, key, code) {
            return false;
        }
        if code == KeyCode::Char(keymap::RECORDED_FAILURES_KEY) {
            let failure_request = self.history.last().and_then(|view| {
                if view.page.ui.evidence_filter_editing()
                    || !view
                        .page
                        .ui
                        .selected_evidence()
                        .is_some_and(EvidenceTable::is_work_log)
                {
                    return None;
                }
                Some(view.page.ui.selected_work_log_failure().map(|entry| {
                    (
                        WorkAnchor {
                            source: entry.id.source_id.clone(),
                            session: entry.id.session_id.clone(),
                            worker: entry.id.worker_id.clone(),
                            turn: entry.id.turn_id.clone(),
                        },
                        view.page.snapshot_id,
                        view.page.history_identity.clone(),
                    )
                }))
            });
            if let Some(failure) = failure_request {
                if let Some((anchor, snapshot_id, history_identity)) = failure {
                    self.open_work_log_failure_evidence(
                        sender,
                        anchor,
                        snapshot_id,
                        history_identity,
                    );
                } else {
                    self.message = Some("Selected Activity row is not a failed operation".into());
                }
                return false;
            }
        }
        let view = self.history.last_mut().expect("history exists");
        if keymap::back(key) {
            self.history.pop();
            self.generation = self.generation.wrapping_add(1);
            self.message = None;
            return false;
        }
        if keymap::review(key) {
            match &view.selection {
                HistorySelection::Session(session, _) => {
                    let selection = HistorySelection::Session(session.clone(), SessionView::Review);
                    self.open(sender, selection);
                }
                HistorySelection::Turn(turn) => {
                    let selection = HistorySelection::TurnReview(Box::new(turn.clone()));
                    self.open(sender, selection);
                }
                _ => {}
            }
            return false;
        }
        if key.modifiers == KeyModifiers::CONTROL
            && matches!(key.code, KeyCode::Left | KeyCode::Right)
        {
            return view.page.ui.handle_key(key.code);
        }
        if let Some(destination) = keymap::destination(code) {
            self.switch_view(sender, destination);
            return false;
        }

        if code == KeyCode::Char('s')
            && !view.page.ui.help
            && let Some(occurrence) = view
                .page
                .active_findings()
                .and_then(|browser| browser.inspected_occurrence())
        {
            if self.pending.is_none() && self.prompt_receiver.is_none() {
                let evidence_snapshot = occurrence.position.snapshot_id;
                let source = occurrence.inspected_source();
                let request = match (source, view.page.history_identity.clone()) {
                    (
                        Some(
                            crate::FindingSource::Command(reference)
                            | crate::FindingSource::CompanionCommand { reference, .. },
                        ),
                        Some(history_identity),
                    ) => {
                        let (delivery, receiver) = prompt_channel(PromptKind::Investigation);
                        Some((
                            WorkCommand::RevealInvestigation {
                                reference,
                                history_identity: Some(history_identity),
                                delivery,
                            },
                            receiver,
                        ))
                    }
                    (Some(crate::FindingSource::Telemetry(span)), Some(history_identity))
                        if span.history_identity == history_identity =>
                    {
                        let (delivery, receiver) = prompt_channel(PromptKind::Telemetry);
                        Some((WorkCommand::RevealTelemetry(span, delivery), receiver))
                    }
                    (Some(crate::FindingSource::Log(log)), Some(history_identity))
                        if log.history_identity == history_identity =>
                    {
                        let (delivery, receiver) = prompt_channel(PromptKind::TelemetryLog);
                        Some((WorkCommand::RevealTelemetryLog(log, delivery), receiver))
                    }
                    (Some(crate::FindingSource::Evaluation(detail)), Some(history_identity)) => {
                        let (delivery, receiver) = prompt_channel(PromptKind::Evaluation);
                        Some((
                            WorkCommand::RevealFailedEvalFinding {
                                detail,
                                history_identity,
                                evidence_snapshot,
                                delivery,
                            },
                            receiver,
                        ))
                    }
                    _ => None,
                };
                if let Some((command, receiver)) = request {
                    self.request(
                        sender,
                        WorkspaceRequest::Work(command),
                        Change::FindingSource { cancelled: false },
                    );
                    if self.pending.is_some() {
                        self.prompt_receiver = Some(receiver);
                    }
                } else {
                    self.message = Some("Protected source unavailable for this finding".into());
                }
            }
            return false;
        }

        if !view.page.ui.help
            && view
                .page
                .active_findings()
                .is_some_and(|browser| browser.key(code, &self.agents.catalog_labels))
        {
            return false;
        }
        let work_log_command_enter = code == KeyCode::Enter
            && !view.page.ui.help
            && view.page.ui.selected_evidence().is_some_and(|table| {
                table.is_work_log()
                    && table
                        .work_log
                        .get(view.page.ui.evidence_actual_row().unwrap_or(usize::MAX))
                        .is_some_and(|entry| {
                            entry.action == WorkLogAction::Command && entry.detail.is_some()
                        })
            });
        let change_diff_enter = code == KeyCode::Enter
            && !view.page.ui.help
            && matches!(
                view.selection,
                HistorySelection::Session(_, SessionView::Changes)
            )
            && view.page.ui.selected_title() == Some("Changes");
        if view.page.ui.evidence_key(code) && !work_log_command_enter && !change_diff_enter {
            return false;
        }
        if change_diff_enter {
            let index = view.page.ui.evidence_actual_row().unwrap_or(0);
            let Some(operation) = view.page.operation_details.get(index).cloned() else {
                self.message = Some("No recorded file edit is available for this row".into());
                return false;
            };
            let Some(history_identity) = view.page.history_identity.clone() else {
                self.message = Some("File change detail needs a pinned history identity".into());
                return false;
            };
            let selected_path =
                (!operation.label.trim().is_empty()).then(|| operation.label.trim().to_owned());
            let original_source_label = match &view.selection {
                HistorySelection::Session(session, _) => session.provider_label().to_owned(),
                _ => String::new(),
            };
            let selection = crate::workbench::ReviewEditSelection {
                operation,
                snapshot_id: view.page.snapshot_id,
                history_identity,
            };
            self.request(
                sender,
                WorkspaceRequest::Work(WorkCommand::RevealChangeDiff {
                    selection: Box::new(selection),
                    selected_path,
                    original_source_label,
                }),
                Change::Work(None),
            );
            return false;
        }
        if code == KeyCode::Char('o') && view.page.ui.selected_title() == Some("Traces") {
            let origin = view
                .page
                .ui
                .selected_evidence_export()
                .map(|(title, _, position, _)| (title.to_owned(), position));
            let targets = view
                .page
                .ui
                .selected_trace_operation_targets()
                .map(|targets| targets.to_vec())
                .unwrap_or_default();
            match (targets.as_slice(), origin) {
                ([], _) => {
                    self.message = Some("The selected trace has no exact linked operation".into());
                }
                ([target], Some(origin)) => {
                    match view.page.jump_to_trace_operation(target, origin) {
                        Ok(()) => self.message = None,
                        Err(message) => self.message = Some(message.into()),
                    }
                }
                ([_, _, ..], Some(origin)) => {
                    view.page.trace_picker = Some(TraceOperationPicker {
                        targets,
                        selection: ListState::default().with_selected(Some(0)),
                        origin,
                    });
                    self.message = None;
                }
                (_, None) => {
                    self.message = Some("The selected trace row is unavailable".into());
                }
            }
            return false;
        }
        if code == KeyCode::Esc
            && view.page.trace_return.is_some()
            && view
                .page
                .operation_table
                .active_ref(&view.page.ui)
                .is_some_and(|table| !table.expanded())
        {
            if let Some((title, position)) = view.page.trace_return.take() {
                view.page.ui.restore_view(Some(&title), position);
            }
            return false;
        }
        if let Some(table) = view.page.operation_table.active(&view.page.ui) {
            if code == KeyCode::Char('t')
                && table
                    .selected_row()
                    .is_some_and(|row| row.mcp_event.is_some())
            {
                if self.pending.is_none() {
                    if let Some((source, event_id, revision)) =
                        table.selected_row().and_then(|row| row.mcp_event.as_ref())
                        && let Ok(source_id) = ExtensionId::parse(source.clone())
                    {
                        let selection = HistorySelection::McpTraces {
                            source_id,
                            event_id: event_id.clone(),
                            revision: *revision,
                            snapshot_id: view.page.snapshot_id,
                        };
                        self.open(sender, selection);
                    } else {
                        self.message = Some("Select a retained MCP call to open its traces".into());
                    }
                }
                return false;
            }
            if table.key(code) {
                return false;
            }
        }
        if code == KeyCode::Char('v') && view.active_analytics().is_none() {
            self.toggle_review_visibility(sender);
            return false;
        }
        if code == KeyCode::Char('E') && self.pending.is_none() && evaluation_details(view) {
            view.page.evaluation_picker = Some(ListState::default().with_selected(Some(0)));
            self.message = None;
            return false;
        }
        if code == KeyCode::Char('d') && self.pending.is_none() && telemetry_details(view) {
            self.work = Some(Workbench::new(
                WorkResult::TelemetrySpans(view.page.telemetry_spans.clone()),
                None,
            ));
            self.message = None;
            return false;
        }
        if matches!(code, KeyCode::Char('d' | 'D')) {
            self.open_collection_diagnostics();
            return false;
        }
        let mcp_pane = view.page.ui.selected_title() == Some("MCP");
        if code == KeyCode::Char('m')
            && !mcp_pane
            && let HistorySelection::Session(session, mode) = &view.selection
        {
            if matches!(mode, SessionView::Overview) {
                let anchor = WorkAnchor::from(session);
                self.open_prompts(sender, anchor);
            } else {
                let session = session.clone();
                self.select_session_mode(sender, session, SessionView::Overview);
            }
            return false;
        }
        if code == KeyCode::Char('e')
            && !view.page.ui.help
            && view.page.reviewing()
            && let HistorySelection::TurnReview(turn) = &view.selection
        {
            let target = view
                .page
                .ui
                .evidence_actual_row()
                .and_then(|index| view.page.turn_review_targets.as_ref()?.events.get(index));
            let operation = target.and_then(|(event_id, revision)| {
                view.page.operation_details.iter().find(|entry| {
                    entry.kind == OperationDetailKind::Edit
                        && entry.event_id == *event_id
                        && entry.revision == *revision
                        && entry.source_id == turn.harness_id
                        && entry.session_id == turn.session_id
                        && entry.turn_id == turn.turn_id
                })
            });
            if let Some(operation) = operation
                && view.page.review_edit_preview
                && turn.worker_id.is_none()
                && view.page.snapshot_id == turn.snapshot_id
                && let Some(identity) = &view.page.history_identity
            {
                let (delivery, receiver) = prompt_channel(PromptKind::Edit);
                let selection = ReviewEditSelection {
                    operation: operation.clone(),
                    snapshot_id: view.page.snapshot_id,
                    history_identity: identity.clone(),
                };
                self.request(
                    sender,
                    WorkspaceRequest::Work(WorkCommand::RevealReviewEdit(
                        Box::new(selection),
                        delivery,
                    )),
                    Change::Work(None),
                );
                self.prompt_receiver = Some(receiver);
            } else {
                self.message =
                    Some("No permitted file preview for the selected review item".into());
            }
            return false;
        }
        if code == KeyCode::Char('e')
            && !view.page.ui.help
            && view.page.reviewing()
            && let HistorySelection::Session(session, _) = &view.selection
        {
            let selection = HistorySelection::ReviewEdits(Box::new(session.clone()));
            self.open(sender, selection);
            return false;
        }
        let detail = match code {
            KeyCode::Char('M') => Some(OperationDetailKind::Mcp),
            KeyCode::Char('m') if mcp_pane => Some(OperationDetailKind::Mcp),
            KeyCode::Char('e') if view.page.ui.in_turn => Some(OperationDetailKind::Edit),
            // Command reveal is scoped to the work log; the backfill
            // cancel on the global log keeps priority while running.
            KeyCode::Char('C')
                if view
                    .page
                    .ui
                    .selected_evidence()
                    .is_some_and(|table| table.is_work_log()) =>
            {
                Some(OperationDetailKind::Command)
            }
            KeyCode::Enter if work_log_command_enter => Some(OperationDetailKind::Command),
            _ => None,
        };
        if !view.page.ui.help
            && let Some(kind) = detail
            && view
                .page
                .operation_details
                .iter()
                .any(|entry| entry.kind == kind)
        {
            let selected = if let Some(table) = view.page.operation_table.active(&view.page.ui) {
                let event = table.selected_row().and_then(|row| row.mcp_event.as_ref());
                let matched = view
                    .page
                    .operation_details
                    .iter()
                    .filter(|entry| entry.kind == kind)
                    .position(|entry| {
                        event.is_some_and(|(source, id, revision)| {
                            entry.source_id == *source
                                && entry.event_id == *id
                                && entry.revision == *revision
                        })
                    });
                let Some(index) = matched else {
                    self.message = Some("No payload reference for the selected operation".into());
                    return false;
                };
                index
            } else if let Some(detail) = view
                .page
                .ui
                .selected_evidence()
                .and_then(|table| table.work_log.get(view.page.ui.evidence_actual_row()?))
                .and_then(|entry| entry.detail.as_ref())
            {
                // Work log reveal: preselect the exact occurrence behind
                // the selected entry (worker included); never fall back
                // to another operation's detail.
                let matched = view
                    .page
                    .operation_details
                    .iter()
                    .filter(|entry| entry.kind == kind)
                    .position(|entry| {
                        entry.source_id == detail.source_id
                            && entry.session_id == detail.session_id
                            && entry.worker_id == detail.worker_id
                            && entry.turn_id == detail.turn_id
                            && entry.operation_id == detail.operation_id
                            && entry.event_id == detail.event_id
                            && entry.revision == detail.revision
                    });
                let Some(index) = matched else {
                    self.message =
                        Some("No permitted detail for the selected work-log operation".into());
                    return false;
                };
                index
            } else {
                0
            };
            view.page.operation_picker =
                Some((kind, ListState::default().with_selected(Some(selected))));
            self.message = None;
            return false;
        }
        if work_log_command_enter {
            if let Some(actual) = view.page.ui.evidence_actual_row() {
                view.page.ui.evidence_inspection = view
                    .page
                    .ui
                    .selected_evidence()
                    .and_then(|table| table.open_inspection(actual));
            }
            return false;
        }
        match code {
            KeyCode::Esc => {
                self.history.pop();
                self.generation = self.generation.wrapping_add(1);
                self.message = None;
            }
            KeyCode::Char('p') => self.toggle_pause(),
            KeyCode::Char('b' | 'P') => {
                let target = match &view.selection {
                    HistorySelection::Session(session, _) => Some(WorkAnchor::from(session)),
                    HistorySelection::Turn(turn) => Some(WorkAnchor {
                        source: turn.harness_id.clone(),
                        session: turn.session_id.clone(),
                        worker: turn.worker_id.clone(),
                        turn: Some(turn.turn_id.clone()),
                    }),
                    HistorySelection::TurnReview(turn) => Some(WorkAnchor {
                        source: turn.harness_id.clone(),
                        session: turn.session_id.clone(),
                        worker: turn.worker_id.clone(),
                        turn: Some(turn.turn_id.clone()),
                    }),
                    HistorySelection::McpSearch { scope, .. } => scope.anchor(),
                    HistorySelection::All(_)
                    | HistorySelection::McpTraces { .. }
                    | HistorySelection::ReviewEdits(_)
                    | HistorySelection::PermissionTimeline(_)
                    | HistorySelection::PermissionEvent(_) => None,
                };
                if code == KeyCode::Char('b') {
                    self.request(
                        sender,
                        WorkspaceRequest::Work(WorkCommand::Tasks(None)),
                        Change::Work(target),
                    );
                } else if let Some(anchor) = target {
                    self.open_prompts(sender, anchor);
                }
            }
            KeyCode::Char('y') if view.page.reviewing() => {
                if let HistorySelection::Session(session, _) = &view.selection
                    && crate::reviewed::can_mark_reviewed(session)
                {
                    let session = session.clone();
                    self.request(
                        sender,
                        WorkspaceRequest::MarkReviewed(session.clone()),
                        Change::MarkReviewed(session),
                    );
                    if self.pending.is_some() {
                        self.message = Some("Marking reviewed…".into());
                    }
                }
            }
            KeyCode::Char('n') if view.page.reviewing() => {
                if let HistorySelection::Session(session, _) = &view.selection {
                    let session = session.clone();
                    self.request(
                        sender,
                        WorkspaceRequest::Work(WorkCommand::ReviewNotes(session)),
                        Change::Work(None),
                    );
                }
            }
            KeyCode::Char('t' | '8') if !view.page.ui.help => {
                if let HistorySelection::Session(session, kind) = &view.selection
                    && !matches!(kind, SessionView::Traces)
                {
                    let selection = HistorySelection::Session(session.clone(), SessionView::Traces);
                    self.open(sender, selection);
                }
            }
            keymap::OLDER if !view.page.ui.help => {
                if let Some(before) = view.page.ui.older_cursor().cloned() {
                    let selection = view.selection.clone();
                    self.request(
                        sender,
                        self.history_request(selection, Some(before)),
                        Change::OlderHistory,
                    );
                }
            }
            keymap::NEWER if self.pending.is_none() && !view.page.ui.help => {
                if let Some(mut newer) = view.newer.pop_back() {
                    newer.inherit_filters(&view.page);
                    view.page = newer;
                }
            }
            keymap::LATEST | KeyCode::Char('R') => {
                let selection = view.selection.clone();
                self.request(
                    sender,
                    self.history_request(selection, None),
                    Change::LatestHistory,
                );
            }
            KeyCode::Char('T') if view.page.ui.turn_available && !view.page.ui.help => {
                view.page.turn_picker = Some(ListState::default().with_selected(Some(0)));
            }
            key => return view.page.ui.handle_key(key),
        }
        false
    }

    fn open_investigation(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        kind: InvestigationKind,
    ) {
        if self
            .pending
            .as_ref()
            .is_some_and(Change::supersedable_by_navigation)
            && !matches!(
                self.pending,
                Some(Change::InvestigationMetadata { cancelled: true })
            )
        {
            self.generation = self.generation.wrapping_add(1);
            self.supersede_pending_request();
        }
        if self.pending.is_some() {
            return;
        }
        let (owner, identity, snapshot) = match self.history.last() {
            Some(view) => {
                if view.page.ui.help
                    || view.page.turn_picker.is_some()
                    || view.page.operation_picker.is_some()
                    || view.page.evaluation_picker.is_some()
                {
                    return;
                }
                let owner = match &view.selection {
                    HistorySelection::McpSearch { scope, .. } => scope.anchor(),
                    HistorySelection::All(_)
                    | HistorySelection::McpTraces { .. }
                    | HistorySelection::ReviewEdits(_)
                    | HistorySelection::PermissionTimeline(_)
                    | HistorySelection::PermissionEvent(_) => None,
                    HistorySelection::Session(row, _) => Some(WorkAnchor::from(row)),
                    HistorySelection::Turn(row) => Some(WorkAnchor {
                        source: row.harness_id.clone(),
                        session: row.session_id.clone(),
                        worker: row.worker_id.clone(),
                        turn: Some(row.turn_id.clone()),
                    }),
                    HistorySelection::TurnReview(row) => Some(WorkAnchor {
                        source: row.harness_id.clone(),
                        session: row.session_id.clone(),
                        worker: row.worker_id.clone(),
                        turn: Some(row.turn_id.clone()),
                    }),
                };
                (
                    owner,
                    view.page.history_identity.clone(),
                    Some(view.page.snapshot_id),
                )
            }
            None => {
                if self.agents.help || self.agents.editing {
                    return;
                }
                let row = self.agents.current();
                (
                    row.map(WorkAnchor::from),
                    row.and_then(|row| row.history_identity.clone()),
                    row.map(|row| row.snapshot_id),
                )
            }
        };
        self.start_investigation(sender, Investigation::new(owner, identity, snapshot, kind));
    }

    fn open_recorded_failures(&mut self, sender: &mpsc::Sender<WorkspaceRequest>) {
        if self.pending.is_some() {
            if self
                .pending
                .as_ref()
                .is_some_and(Change::supersedable_by_navigation)
                && !matches!(
                    self.pending,
                    Some(Change::InvestigationMetadata { cancelled: true })
                )
            {
                self.generation = self.generation.wrapping_add(1);
                self.supersede_pending_request();
            } else if self.foreground_read.is_none()
                && !matches!(
                    self.pending,
                    Some(
                        Change::RefreshSessions | Change::InvestigationMetadata { cancelled: true }
                    )
                )
            {
                return;
            }
        }
        let Some(row) = self.agents.current() else {
            self.message = Some("Select an Agents row first".into());
            return;
        };
        let investigation = Investigation::recorded_failures(
            WorkAnchor::from(row),
            row.history_identity.clone(),
            row.snapshot_id,
            self.agents
                .catalog
                .as_ref()
                .and_then(|page| page.local_history_file),
        );
        self.cancel_foreground_read();
        self.roster_refresh = None;
        self.enriching_roster = None;
        self.start_investigation(sender, investigation);
    }

    /// Open recorded failure evidence for the exact failed Work log scope.
    /// Selection, scroll, filter and detail state of the Activity view stay
    /// untouched underneath, so Esc/Back returns to the same row.
    fn open_work_log_failure_evidence(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        anchor: WorkAnchor,
        snapshot_id: ReadSnapshot,
        history_identity: Option<String>,
    ) {
        if self.pending.is_some()
            && self.foreground_read.is_none()
            && !matches!(
                self.pending,
                Some(Change::RefreshSessions | Change::InvestigationMetadata { cancelled: true })
            )
        {
            return;
        }
        let investigation = Investigation::recorded_failures(
            anchor,
            history_identity,
            snapshot_id,
            self.agents
                .catalog
                .as_ref()
                .and_then(|page| page.local_history_file),
        );
        self.cancel_foreground_read();
        self.roster_refresh = None;
        self.enriching_roster = None;
        self.start_investigation(sender, investigation);
    }

    fn start_investigation(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        investigation: Investigation,
    ) {
        let turns = investigation.worker_turn_request();
        let failures = investigation.initial_failure_read();
        self.investigation = Some(investigation);
        self.message = None;
        if let Some(command) = turns {
            self.roster_refresh = None;
            self.enriching_roster = None;
            self.request(
                sender,
                WorkspaceRequest::Work(command),
                Change::InvestigationMetadata { cancelled: false },
            );
        } else if let Some(read) = failures {
            self.read_investigation(sender, read);
        }
    }

    fn read_investigation(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        request: Box<InvestigationRead>,
    ) {
        let change = if request.kind.is_private() {
            Change::Investigation
        } else {
            Change::InvestigationMetadata { cancelled: false }
        };
        self.request(
            sender,
            WorkspaceRequest::Work(WorkCommand::Investigate(request)),
            change,
        );
    }

    fn read_investigation_turns(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        command: WorkCommand,
    ) {
        self.message = None;
        self.request(
            sender,
            WorkspaceRequest::Work(command),
            Change::InvestigationMetadata { cancelled: false },
        );
    }

    fn close_investigation(&mut self) {
        self.investigation = None;
        self.prompt_receiver = None;
        self.message = None;
        if matches!(
            self.deferred_request,
            Some((_, Change::InvestigationMetadata { .. }))
        ) {
            self.deferred_request = None;
        }
        // The native read lane drops its ticket immediately. Older loaders
        // use an ordered channel, so ignore the closed view's reply before
        // starting a queued replacement.
        if matches!(self.pending, Some(Change::InvestigationMetadata { .. }))
            && !self.cancel_foreground_read()
        {
            self.pending = Some(Change::InvestigationMetadata { cancelled: true });
        }
    }

    fn context(&self) -> keymap::Context {
        if self.work.is_some() {
            keymap::Context::Workbench
        } else if self.investigation.is_some() {
            keymap::Context::Investigation
        } else if self.view_io.form.is_some() || self.view_io.review_form.is_some() {
            keymap::Context::Form
        } else if self.prompt_nav.is_some() {
            keymap::Context::Prompts
        } else if let Some(view) = self.history.last() {
            match &view.selection {
                HistorySelection::Session(_, SessionView::Overview) => keymap::Context::Overview,
                HistorySelection::Session(_, SessionView::Review)
                | HistorySelection::TurnReview(_) => keymap::Context::Review,
                HistorySelection::Session(_, SessionView::Activity)
                | HistorySelection::All(WorkspaceView::Activity) => keymap::Context::Activity,
                HistorySelection::Session(_, SessionView::Changes) => keymap::Context::Changes,
                _ => keymap::Context::Evidence,
            }
        } else {
            keymap::Context::CommandCenter
        }
    }

    fn focus(&mut self) -> keymap::Focus {
        if self.help.is_open() {
            return keymap::Focus::Help;
        }
        if self.palette.is_open() {
            return if self.palette.kind() == Some(palette::Kind::Sessions) {
                keymap::Focus::SessionChooser
            } else {
                keymap::Focus::Palette
            };
        }
        if self.inspect_picker.is_open() {
            return keymap::Focus::InspectPicker;
        }
        if self.prompt.is_some() {
            return keymap::Focus::PrivatePrompt;
        }
        if let Some(nav) = &self.prompt_nav {
            return match nav.focus() {
                prompt::PromptFocus::Reader => keymap::Focus::PromptReader,
                prompt::PromptFocus::Chooser => keymap::Focus::PromptChooser,
                prompt::PromptFocus::Navigator => keymap::Focus::PromptNavigator,
            };
        }
        if self.view_io.form.is_some() || self.view_io.review_form.is_some() {
            return keymap::Focus::ExportForm;
        }
        if let Some(work) = &self.work {
            return if work.editing() {
                keymap::Focus::WorkbenchEditor
            } else {
                keymap::Focus::Workbench
            };
        }
        if self.investigation.is_some() {
            return keymap::Focus::Investigation;
        }
        if self.agents.editing {
            return keymap::Focus::AgentSearch;
        }
        if let Some(view) = self.history.last_mut() {
            if view.page.ui.help {
                return keymap::Focus::Help;
            }
            if view.page.turn_picker.is_some()
                || view.page.operation_picker.is_some()
                || view.page.evaluation_picker.is_some()
                || view.page.trace_picker.is_some()
            {
                return keymap::Focus::HistoryChooser;
            }
            if view.page.ui.evidence_inspection.is_some() {
                return keymap::Focus::EvidenceInspection;
            }
            if view
                .page
                .operation_table
                .active(&view.page.ui)
                .is_some_and(|table| table.editing_filter())
                || view
                    .page
                    .active_findings()
                    .is_some_and(|browser| browser.editing_filter())
                || matches!(
                    view.active_analytics_mut(),
                    Some(analytics::HistoryAnalytics::Metrics(browser)) if browser.editing_filter()
                )
                || view.page.ui.evidence_filter_editing()
            {
                return keymap::Focus::HistorySearch;
            }
            return keymap::Focus::HistoryTable;
        }
        keymap::Focus::CommandCenter
    }

    fn selected_session(&self) -> Option<&RecordedSession> {
        match self.history.last().map(|view| &view.selection) {
            Some(HistorySelection::Session(row, _)) => Some(row),
            Some(HistorySelection::ReviewEdits(row)) => Some(row.as_ref()),
            Some(_) => None,
            None => self.agents.current(),
        }
    }

    fn current_anchor(&self) -> Option<WorkAnchor> {
        match self.history.last().map(|view| &view.selection) {
            Some(HistorySelection::Session(row, _)) => Some(WorkAnchor::from(row)),
            Some(HistorySelection::Turn(row)) => Some(WorkAnchor {
                source: row.harness_id.clone(),
                session: row.session_id.clone(),
                worker: row.worker_id.clone(),
                turn: Some(row.turn_id.clone()),
            }),
            Some(HistorySelection::TurnReview(row)) => Some(WorkAnchor {
                source: row.harness_id.clone(),
                session: row.session_id.clone(),
                worker: row.worker_id.clone(),
                turn: Some(row.turn_id.clone()),
            }),
            Some(HistorySelection::McpSearch { scope, .. }) => scope.anchor(),
            Some(HistorySelection::PermissionTimeline(route)) => Some(route.owner.clone()),
            Some(HistorySelection::PermissionEvent(event)) => Some(event.owner.clone()),
            Some(
                HistorySelection::All(_)
                | HistorySelection::McpTraces { .. }
                | HistorySelection::ReviewEdits(_),
            ) => None,
            None => self.agents.current().map(WorkAnchor::from),
        }
    }

    /// Exact Review scope for copy/export/save. The shell never builds a
    /// provider identity; the anchor comes from the selected recorded row.
    fn review_anchor(&self) -> Option<WorkAnchor> {
        match self.history.last().map(|view| &view.selection) {
            Some(HistorySelection::Session(row, SessionView::Review)) => {
                Some(WorkAnchor::from(row))
            }
            Some(HistorySelection::TurnReview(turn)) => Some(WorkAnchor {
                source: turn.harness_id.clone(),
                session: turn.session_id.clone(),
                worker: turn.worker_id.clone(),
                turn: Some(turn.turn_id.clone()),
            }),
            _ => None,
        }
    }

    fn pinned_review_query(&self) -> Option<crate::workbench::PinnedReviewQuery> {
        let view = self.history.last()?;
        let anchor = self.review_anchor()?;
        Some(crate::workbench::PinnedReviewQuery {
            all_workers: matches!(
                view.selection,
                HistorySelection::Session(_, SessionView::Review)
            ),
            anchor,
            snapshot_id: view.page.snapshot_id,
            history_identity: view.page.history_identity.clone()?,
            version: match &view.selection {
                HistorySelection::Session(row, _) => Some(row.review_version),
                _ => None,
            },
            before: view.page.review_before.clone(),
            include_reviews: self.include_reviews,
            events: view.page.review_events.clone(),
        })
    }

    fn review_controls_focused(&self) -> bool {
        self.history.last().is_some_and(|view| {
            view.page.reviewing() || matches!(view.selection, HistorySelection::TurnReview(_))
        })
    }

    fn review_control_count(&self) -> usize {
        REVIEW_CONTROLS.len()
    }

    fn move_review_control(&mut self, forward: bool) {
        let count = self.review_control_count();
        if count == 0 {
            return;
        }
        let Some(view) = self.history.last_mut() else {
            return;
        };
        let next = match view.page.review_control {
            None if forward => 0,
            None => count - 1,
            Some(current) if forward => (current + 1).min(count - 1),
            Some(current) => current.saturating_sub(1),
        };
        view.page.review_control = Some(next);
        self.message = Some(format!(
            "Review controls · {} · Enter or Space activates",
            REVIEW_CONTROLS[next].0
        ));
    }

    fn activate_review_control(&mut self, sender: &mpsc::Sender<WorkspaceRequest>) -> bool {
        let Some(view) = self.history.last() else {
            return false;
        };
        let Some(index) = view.page.review_control else {
            return false;
        };
        let key = REVIEW_CONTROLS.get(index).map(|(_, key)| *key);
        let depth = self.history.len();
        self.history
            .last_mut()
            .expect("history exists")
            .page
            .review_control = None;
        let quit = match key {
            Some(']') => self.send_key(sender, plain_code(keymap::OLDER)),
            Some('\u{0}') => self.send_key(sender, plain_code(KeyCode::Esc)),
            Some(key) => self.send_key(sender, plain_key(key)),
            None => false,
        };
        // Activating a button does not move focus into the evidence body.
        // Keep the originating control available after a read or nested form.
        if key != Some('\u{0}')
            && self.history.len() == depth
            && let Some(view) = self.history.last_mut()
        {
            view.page.review_control = Some(index);
        }
        quit
    }

    fn help_available(&mut self, key: event::KeyEvent) -> bool {
        if self.prompt.is_some() {
            return false;
        }
        if self.prompt_nav.is_some() && self.focus() == keymap::Focus::PromptReader {
            return false;
        }
        if key.code == KeyCode::F(1) {
            return true;
        }
        if key.code == KeyCode::Char('?') {
            let focus = self.focus();
            return !focus.text_entry() && !focus.chooser();
        }
        false
    }

    fn open_help(&mut self) {
        let context = self.context();
        let title = if self.palette.is_open() {
            match self.palette.kind() {
                Some(palette::Kind::Sessions) => "Choose agent session",
                _ => "Command palette",
            }
        } else if self.inspect_picker.is_open() {
            "Inspect destinations"
        } else {
            context.title()
        };
        let mut sections = {
            let model = decision_commands::CommandModel::new(context, |id| self.command_state(id));
            model.available_help_sections()
        };
        let mut current = Vec::new();
        if self.home.active && self.inbox_state.is_some() {
            current.push("Review inbox (AGENTURM_EVIDENCE_INBOX=1 opens it directly): ↑↓ select · Enter open · Esc back to Agents · f or 0-4 filter · # notes and references · R reload. The queue shows one row per run.".into());
        }
        if self.home.active && self.decision_home.is_some() {
            current.push("m Mark reviewed · w View changes · u Undo".into());
            current.push("Decision Home: ↑↓ select · Enter open · Esc back · w View changes · m Mark reviewed · u Undo · R refresh · # references · f or 0-4 filter · i privacy details".into());
        }
        if self.backfill.is_some() {
            current.push("Work log shows recent backfill. Each runtime can backfill its latest 10 sessions updated within 48 hours. C cancels a running backfill from the Work log table. History keeps previously collected evidence indefinitely.".into());
        }
        if context == keymap::Context::CommandCenter {
            current.push("Today means updated on the local calendar date. Older open requests remain in History → Attention and Home. O History removes only the time limit.".into());
            current.push("Chip counts keep the other filters and include folded rows on this page. Tab / Shift+Tab cycles all six states; Y selects To review. E toggles Failed/interrupted runs. Esc clears a finished search; a resets all roster filters.".into());
            current.push("Last state: an open request takes priority. With incomplete request history, Running or Completed is the last reported lifecycle, not a claim that the agent is working or ready now. A dash (—) means no state to summarize.".into());
            current.push("Mouse: click tabs and filters, click a task to select, double-click to inspect, wheel to scroll. Hold Shift in most terminals to select text, or set AGENTURM_NO_MOUSE=1.".into());
            if let Some(row) = self.agents.current() {
                current.push(format!(
                    "Selected project: {}",
                    visible_text(command_center::project(row))
                ));
            }
            if self.agents.session_scope.is_some() {
                current.push(format!(
                    "Scope: {} · {} relationship(s) excluded · {} parent(s) outside page",
                    if self.agents.subtree_scope {
                        "exact agent + delegated subtree"
                    } else {
                        "exact agent"
                    },
                    self.agents.subtree_unsupported,
                    self.agents.subtree_outside_page
                ));
            }
            let notice = self.message.as_deref().or_else(|| {
                self.agents
                    .catalog
                    .as_ref()
                    .and_then(|catalog| catalog.notice.as_deref())
            });
            if let Some(notice) = notice {
                let (summaries, _) = classified_notice_lines(notice);
                if !summaries.is_empty() {
                    sections.insert(0, ("COLLECTION STATUS", summaries));
                }
            }
        }
        if let Some(help) = self
            .history
            .last()
            .and_then(|view| view.active_analytics())
            .map(|analytics| analytics.help())
        {
            current.extend(help.lines().map(str::to_owned));
        }
        if let Some(view) = self.history.last() {
            if let HistorySelection::Session(session, mode) = &view.selection {
                current.push(format!(
                    "Session {} · {:?}",
                    visible_text(&self.agents.catalog_labels.session_name(session)),
                    mode
                ));
                if inspector::Tab::from_view(*mode).is_some() {
                    current.push(format!(
                        "Session section {} · Tab / Shift+Tab or ←/→ switch · ↑↓ read · Esc back",
                        self.inspector_tab().label()
                    ));
                    current.push(
                        "Recorded lifecycle describes stored evidence, not live process state."
                            .into(),
                    );
                }
            }
            if let Some(nav) = &self.prompt_nav {
                let scope = nav.scope();
                current.push(format!(
                    "Prompts · {} / {} · worker {} · turn {}",
                    visible_text(&scope.source),
                    visible_text(&scope.session),
                    scope.worker.as_deref().unwrap_or("session scope"),
                    scope.turn.as_deref().unwrap_or("all recorded turns"),
                ));
                current.push(format!("Prompt status · {}", nav.status_line()));
                current.push("Esc returns to the previous view · ← opens the request list".into());
            }
            if view.page.ui.in_turn {
                current.push("Recorded turn scope · Esc returns to the containing page".into());
            }
            if view.page.ui.turn_available {
                current.push("T selects one recorded turn from this page".into());
            }
            if view.page.reviewing() || matches!(view.selection, HistorySelection::TurnReview(_)) {
                current.push(
                    "Review controls: Tab / Shift+Tab moves visible controls and Enter or Space activates the focused one."
                        .into(),
                );
                current.push(
                    "Review findings, excerpts, decisions and copy/export actions are listed under KEY ACTIONS with current availability."
                        .into(),
                );
                current.push(
                    "Review Git capture and workspace mapping need a verified workspace binding; the shell refuses without one"
                        .into(),
                );
                if view.page.ui.selected_title().is_some() {
                    current.push(
                        "Review escapes one layer: excerpt chooser → edit list → Review → inspector/roster"
                            .into(),
                    );
                }
            }
            if view.page.ui.selected_evidence().is_some() {
                current.push(
                    "Evidence filter · / edits the page-local query · Enter applies · Esc clears; the committed filter follows older/newer pages"
                        .into(),
                );
                current.push(
                    "Evidence keys · Home/End select first/last · PgUp/PgDn scroll detail · Enter inspects · t follows a linked trace where the row carries one"
                        .into(),
                );
            }
            if telemetry_details(view) {
                current.push("d opens the retained captured text where authorized".into());
            }
            if evaluation_details(view) {
                current.push("E opens trace evaluations for the loaded traces".into());
            }
            if view
                .page
                .operation_details
                .iter()
                .any(|entry| entry.kind == OperationDetailKind::Mcp)
            {
                current.push("M opens retained MCP payloads for this page".into());
            }
        }
        if let Some(work) = &self.work {
            current.extend(work.context_help());
            current.push(
                "Workflow and saved-task editors keep unsaved drafts while help is open".into(),
            );
        }
        if matches!(
            context,
            keymap::Context::CommandCenter
                | keymap::Context::Overview
                | keymap::Context::Review
                | keymap::Context::Activity
                | keymap::Context::Changes
                | keymap::Context::Evidence
                | keymap::Context::Workbench
        ) {
            current.push(
                "Primary navigation · 1 Agents · 2 Work log · I Inspect. Inspect opens MCP, Traces, Host, Metrics, Findings, Operations and Usage in one picker; numeric 1–7 mappings stay available. 7 opens recorded findings; d opens collection diagnostics.".into(),
            );
        }
        if self.inspect_picker.is_open() {
            current.push(
                "Inspect picker · MCP, Traces, Host, Metrics, Findings, Operations and Usage · type to filter, Tab / Shift+Tab cycles Search, visible destinations and Back, ↑↓ moves, Enter opens the focused control, Esc or Back returns to the exact origin".into(),
            );
        }
        let priority = match context {
            keymap::Context::CommandCenter => Some("SESSION"),
            keymap::Context::Overview | keymap::Context::Review | keymap::Context::Prompts => {
                Some("REVIEW AND PROMPTS")
            }
            keymap::Context::Activity | keymap::Context::Changes | keymap::Context::Evidence => {
                Some("SEARCH")
            }
            keymap::Context::Workbench => Some("WORKFLOW AND SAVED WORK"),
            keymap::Context::Investigation => Some("SEARCH"),
            keymap::Context::Form => Some("SYSTEM"),
        };
        if let Some(priority) = priority
            && let Some(position) = sections.iter().position(|(group, _)| *group == priority)
        {
            let first = sections.remove(position);
            sections.insert(0, first);
        }
        if !current.is_empty() {
            // The current workflow appears first, mirroring the reference.
            sections.insert(0, ("THIS VIEW", current));
        }
        if let Some(position) = sections
            .iter()
            .position(|(heading, _)| *heading == "COLLECTION STATUS")
        {
            let status = sections.remove(position);
            sections.insert(0, status);
        }
        let actions = self.help_actions(context);
        if !actions.is_empty() {
            sections.insert(0, ("KEY ACTIONS", actions));
        }
        self.help.open(title, sections);
    }

    fn open_collection_diagnostics(&mut self) {
        let catalog_notice = self
            .agents
            .catalog
            .as_ref()
            .and_then(|catalog| catalog.notice.as_deref())
            .map(str::to_owned);
        let transient = self
            .message
            .as_deref()
            .filter(|message| catalog_notice.as_deref() != Some(*message))
            .map(str::to_owned);
        let mut collection = Vec::new();
        let mut details = Vec::new();
        match catalog_notice.as_deref() {
            Some(notice) => {
                let (summaries, sanitized) = classified_notice_lines(notice);
                collection.extend(summaries);
                details.extend(sanitized);
            }
            None => collection.push(
                "No collection status was reported by this reader; saved history remains readable."
                    .into(),
            ),
        }
        if let Some(message) = transient {
            let lower = message.to_ascii_lowercase();
            let collection_like = [
                "unavailable",
                "error",
                "failed",
                "failure",
                "denied",
                "permission",
                "collection",
                "source",
                "saved history",
                "partial",
                "stale",
                "discovery",
                "otlp",
                "disabled",
                "incomplete",
                "limit",
            ]
            .iter()
            .any(|needle| lower.contains(needle));
            if collection_like {
                let (summaries, sanitized) = classified_notice_lines(&message);
                for summary in summaries {
                    collection.push(format!("Current notice · {summary}"));
                }
                details.extend(sanitized);
            } else {
                collection.push(format!(
                    "Current notice · {}",
                    sanitize_collection_diagnostic(&message)
                ));
            }
        }
        let backfill = match self.backfill {
            Some(progress) => format!(
                "Recent backfill · {} · phase {} · {} selected",
                match progress.state {
                    BackfillState::Idle => "Idle",
                    BackfillState::Running => "Running",
                    BackfillState::Paused => "Paused",
                    BackfillState::Failed => "Failed",
                    BackfillState::Cancelling => "Cancelling",
                    BackfillState::Cancelled => "Cancelled",
                    BackfillState::Completed => "Completed",
                },
                match progress.phase {
                    Some(BackfillPhase::Sessions) => "Sessions",
                    Some(BackfillPhase::Messages) => "Messages",
                    Some(BackfillPhase::Parts) => "Parts",
                    Some(BackfillPhase::Transcript) => "Transcript",
                    None => "unknown",
                },
                progress.selected_sessions
            ),
            None => "Recent backfill · no running backfill reported on this view".into(),
        };
        collection.push(backfill);
        collection.push(
            "Freshness · collection status is from the latest poll; saved history may be older than live sources."
                .into(),
        );
        collection.push(
            "Coverage · recent backfill covers the latest 10 sessions per runtime updated within 48 hours; older or out-of-cap sessions remain readable only where already retained; there is no older-backfill override."
                .into(),
        );
        collection.push(
            "Opening saved history does not start collection or change collection scope.".into(),
        );
        let mut recorded = Vec::new();
        let failed: Vec<&RecordedSession> = self
            .agents
            .catalog
            .as_ref()
            .map(|catalog| {
                catalog
                    .sessions
                    .iter()
                    .filter(|row| {
                        !row.worker_failures.is_empty()
                            || matches!(row.state.as_deref(), Some("failed" | "interrupted"))
                    })
                    .collect()
            })
            .unwrap_or_default();
        if failed.is_empty() {
            recorded.push("No failed or interrupted agent runs on the loaded roster page.".into());
        } else {
            for row in failed.iter().take(8) {
                let name = self.agents.catalog_labels.session_name(row);
                let provider = command_center::provider(row);
                let state = row.state.as_deref().unwrap_or("Unknown");
                let worker_failures = if row.worker_failures.is_empty() {
                    String::new()
                } else {
                    format!(" · {} worker failure(s)", row.worker_failures.len())
                };
                recorded.push(format!(
                    "{} · {} · {}{}",
                    visible_text(&name),
                    provider,
                    state,
                    worker_failures
                ));
            }
            if failed.len() > 8 {
                recorded.push(format!(
                    "… {} more failed or interrupted run(s) on this loaded page",
                    failed.len() - 8
                ));
            }
        }
        recorded.push(
            "Recorded findings are separate from collection health: press 7 for grouped recorded failure metadata; press s on an exact occurrence for its source route and availability."
                .into(),
        );
        let actions = self.help_actions(self.context());
        if !actions.is_empty() {
            collection.insert(0, format!("KEY ACTIONS  {}", actions.join(" · ")));
        }
        let mut sections = vec![
            ("COLLECTION STATUS", collection),
            ("RECORDED AGENT FAILURES", recorded),
        ];
        if !details.is_empty() {
            sections.push(("DETAILS", details));
        }
        self.help.open("Collection diagnostics", sections);
    }

    fn empty_decisions(&self) -> bool {
        self.work
            .as_ref()
            .is_some_and(Workbench::decisions_without_version)
    }

    fn help_actions(&mut self, context: keymap::Context) -> Vec<String> {
        use keymap::{Context, id};

        if self.palette.is_open() || self.inspect_picker.is_open() {
            return vec!["↑↓ Move selection".into(), "Esc Back".into()];
        }
        let preferred: &[&str] = match context {
            Context::CommandCenter if self.home.active => {
                &[id::GO_AGENTS, id::INSPECT, id::PALETTE]
            }
            Context::CommandCenter => &[
                id::RECORDED_FAILURES,
                id::PROMPTS,
                id::INSPECT,
                id::SEARCH,
                id::PALETTE,
                id::GO_ACTIVITY,
            ],
            Context::Overview => &[id::TRACES, id::SESSION_METRICS, id::BACK],
            Context::Review => &[
                id::MARK_REVIEWED,
                id::SESSION_CHANGES,
                id::SESSION_ACTIVITY,
                id::REVIEW_CONTROLS,
                id::BACK,
            ],
            Context::Activity => &[id::SEARCH, id::ACTIVITY_REQUESTS, id::BACK, id::PALETTE],
            Context::Changes | Context::Evidence => &[id::SEARCH, id::INSPECT, id::BACK],
            Context::Prompts => &[
                id::PROMPT_READ,
                id::PROMPT_OLDER,
                id::PROMPT_NEWER,
                id::PROMPT_BACK,
            ],
            Context::Workbench if self.work.as_ref().is_some_and(Workbench::decisions_visible) => {
                &[id::TASK_DECISION_ADD, id::TASK_DECISION_SUPERSEDE, id::BACK]
            }
            Context::Workbench if self.work.as_ref().is_some_and(Workbench::tasks_visible) => {
                &[id::TASK_SEARCH, id::TASK_DECISIONS, id::BACK]
            }
            Context::Workbench => &[id::INSPECT, id::BACK, id::PALETTE],
            Context::Investigation => &[id::BACK],
            Context::Form => &[],
        };
        preferred
            .iter()
            .copied()
            .filter(|action| self.action_unavailable(action).is_none())
            .take(3)
            .map(|action| keymap::hint(&[action]))
            .collect()
    }

    fn first_visit_facts(&self) -> crate::first_visit::ContentFacts {
        let catalog = self.agents.catalog.as_ref();
        let decision_active = self.candidate_home && self.decision_home.is_some();
        let loaded_rows = if decision_active {
            self.decision_sessions_loaded
        } else {
            catalog.map_or(0, |catalog| catalog.sessions.len())
        };
        let notice = catalog
            .and_then(|catalog| catalog.notice.as_deref())
            .unwrap_or_default();
        let pending = self.pending.is_some() || self.roster_refresh.is_some();
        let filtered = if decision_active {
            self.decision_home.as_ref().is_some_and(|presenter| {
                presenter.navigation().filter() != evidence_inbox::InboxFilter::All
            })
        } else {
            !self.agents.search.is_empty()
                || self.agents.filter != Filter::All
                || self.agents.failed_runs_only
                || self.agents.session_scope.is_some()
                || self.agents.time_scope == TimeScope::Today
        };
        let unavailable = if decision_active {
            self.decision_source_failed && loaded_rows == 0 && !pending
        } else {
            catalog.is_none() && !pending && self.message.is_some()
        };
        crate::first_visit::ContentFacts {
            reading: pending && loaded_rows == 0,
            discovering: pending && loaded_rows == 0,
            unavailable,
            stale: !decision_active
                && (notice.contains("showing saved history") || notice.contains("Saved history")),
            filtered,
            saved_only: if decision_active {
                self.decision_saved || self.source == WorkspaceSource::Archive
            } else {
                self.source == WorkspaceSource::Archive || notice.contains("discovery disabled")
            },
            loaded_rows,
            visible_rows: if decision_active {
                self.decision_home
                    .as_ref()
                    .map_or(0, |presenter| presenter.view().len())
            } else {
                self.agents.visible.len()
            },
        }
    }

    fn apply_decision_home(&mut self, page: DecisionHomePage) {
        let DecisionHomePage {
            input,
            selected_owner,
            health,
            visits,
            reviews,
            notice,
            sessions_loaded,
            source_failed,
            saved,
            progressive: _,
        } = page;
        self.decision_health = health;
        self.decision_visits = visits;
        self.decision_reviews = reviews;
        self.decision_home_notice = notice.clone();
        self.decision_sessions_loaded = sessions_loaded;
        self.decision_source_failed = source_failed;
        self.decision_saved = saved;
        self.decision_loaded = true;
        let adopt_full_selection = !self.decision_full_loaded
            && !self.decision_selection_touched
            && self.decision_review.is_none();
        if let Some(presenter) = self.decision_home.as_mut() {
            presenter.update(input);
            if adopt_full_selection && let Some(owner) = selected_owner {
                presenter.select_owner(&evidence_inbox::DecisionOwnerKey::Owner(owner));
            }
        } else {
            let mut presenter = evidence_inbox::decision_home::DecisionHomePresenter::new(input);
            presenter.set_exit_route(evidence_inbox::DecisionExitRoute::Agents);
            if let Some(owner) = selected_owner
                && let Some(row) = presenter
                    .view()
                    .rows()
                    .iter()
                    .find(|row| row.owner_key == owner)
            {
                let id = row.candidate_id.clone();
                presenter.select_id(&id);
            }
            self.decision_home = Some(presenter);
        }
        self.decision_full_loaded = true;
        if let Some(health) = self.decision_health.as_mut() {
            let origin = self
                .decision_home
                .as_ref()
                .and_then(|presenter| presenter.selected_row())
                .map(|row| row.copy.reason.clone());
            health.set_model_origin(origin.map(decision_health::ModelOrigin::new));
        }
        self.message = notice;
    }

    fn apply_decision_home_progress(&mut self, page: DecisionHomePage) {
        let DecisionHomePage {
            input,
            selected_owner,
            health,
            visits,
            reviews,
            notice,
            sessions_loaded,
            source_failed,
            saved,
            progressive: _,
        } = page;
        if self.decision_home.is_some() {
            if let Some(presenter) = self.decision_home.as_mut() {
                presenter.update(input);
            }
            if health.is_some() {
                self.decision_health = health;
            }
            if visits.is_some() {
                self.decision_visits = visits;
            }
            self.decision_reviews = reviews;
        } else {
            self.decision_health = health;
            self.decision_visits = visits;
            self.decision_reviews = reviews;
            let mut presenter = evidence_inbox::decision_home::DecisionHomePresenter::new(input);
            presenter.set_exit_route(evidence_inbox::DecisionExitRoute::Agents);
            if let Some(owner) = selected_owner
                && let Some(row) = presenter
                    .view()
                    .rows()
                    .iter()
                    .find(|row| row.owner_key == owner)
            {
                let id = row.candidate_id.clone();
                presenter.select_id(&id);
            }
            self.decision_home = Some(presenter);
        }
        self.decision_home_notice = notice;
        self.decision_sessions_loaded = sessions_loaded;
        self.decision_source_failed = source_failed;
        self.decision_saved = saved;
        self.decision_loaded = true;
    }

    fn pending_reply_pending(&self) -> bool {
        self.pending_reply.is_some() || matches!(self.pending, Some(Change::ReplyReveal))
    }

    fn search_available(&mut self) -> bool {
        if self.prompt_nav.is_some() {
            return true;
        }
        if self.history.is_empty() {
            return self.agents.catalog.is_some();
        }
        let Some(view) = self.history.last_mut() else {
            return false;
        };
        if view.page.ui.help {
            return false;
        }
        view.page.ui.selected_evidence().is_some()
            || view.page.operation_table.active(&view.page.ui).is_some()
            || view.page.active_findings().is_some()
            || matches!(
                view.active_analytics(),
                Some(analytics::HistoryAnalytics::Metrics(_))
            )
            || view.page.ui.work_log_available()
    }

    fn action_unavailable(&mut self, id: &str) -> Option<&'static str> {
        if id == keymap::id::TASK_DECISION_SUPERSEDE && self.empty_decisions() {
            return Some("No decision version is selected");
        }
        if self.work.as_ref().is_some_and(Workbench::editing)
            && !matches!(
                id,
                keymap::id::HELP | keymap::id::THEMES | keymap::id::PALETTE
            )
        {
            return Some("Finish or explicitly cancel the active editor first");
        }
        let catalog_ready = self
            .agents
            .catalog
            .as_ref()
            .is_some_and(|catalog| !catalog.sessions.is_empty());
        let session = self.selected_session().is_some();
        let anchor = self.current_anchor().is_some();
        let history = !self.history.is_empty();
        let loaded = self.loaded_view().is_some();
        let refreshing = self.pending.is_none();
        match id {
            keymap::id::SESSION_CHOOSER | keymap::id::SCOPE_TODAY | keymap::id::SCOPE_HISTORY => {
                (!catalog_ready).then_some("No session page is loaded")
            }
            keymap::id::FAILED_RUNS => (!catalog_ready).then_some("No session page is loaded"),
            keymap::id::RECORDED_FAILURES => (self.home.active || self.agents.current().is_none())
                .then_some("Select an Agents row first"),
            keymap::id::SESSION_SUBTREE => (self.agents.session_scope.is_none())
                .then_some("Choose an exact agent session first"),
            keymap::id::INSPECTOR_SECTIONS => self
                .inspector_session()
                .is_none()
                .then_some("Open the session inspector first"),
            keymap::id::SCOPE_SELECTED => (!anchor).then_some("Select an exact session or turn"),
            keymap::id::SCOPE_ALL => (!history).then_some("Open a retained evidence view first"),
            keymap::id::LIVE_REFRESH | keymap::id::RETRY_CONNECTION => {
                (!refreshing).then_some("Wait for the current read to finish")
            }
            keymap::id::HISTORY_COMMANDS
            | keymap::id::HISTORY_INSTRUCTIONS
            | keymap::id::HISTORY_FAILED_COMMAND => {
                (!anchor).then_some("Private phrase search needs a selected session or turn")
            }
            keymap::id::REVIEW | keymap::id::PROMPTS => {
                (!anchor).then_some("Select an exact session or turn first")
            }
            keymap::id::REVIEW_NOTES => {
                (!self.review_controls_focused()).then_some("Open a session or turn Review first")
            }
            keymap::id::MARK_REVIEWED => match self.selected_session() {
                None => Some("Select an exact session first"),
                Some(row) if row.reviewed => {
                    Some("Review already acknowledged for this exact version")
                }
                Some(row) if !row.review_status_known => {
                    Some("Review state is unknown for this selection")
                }
                Some(_) => None,
            },
            keymap::id::REPLY => {
                if self.current_reply_entry().is_some() {
                    None
                } else if self.pending_reply.is_some() || self.pending_reply_pending() {
                    Some("Agent reply is loading; wait for the current read")
                } else if self
                    .conversation
                    .as_ref()
                    .and_then(|page| page.access.as_ref())
                    .is_some_and(|access| !access.granted)
                {
                    Some("Agent reply needs permission · press a to manage reply access")
                } else if self.conversation_pending.is_some() {
                    Some("Agent reply is still loading")
                } else {
                    Some("No visible agent reply for this selection")
                }
            }
            keymap::id::MANAGE_REPLY_ACCESS => self
                .current_overview_access()
                .is_none()
                .then_some("Reply access metadata is unavailable for this selection"),
            keymap::id::TRACES => {
                let mcp_trace = self.history.last_mut().is_some_and(|view| {
                    view.page
                        .operation_table
                        .active(&view.page.ui)
                        .and_then(|table| table.selected_row())
                        .is_some_and(|row| row.mcp_event.is_some())
                });
                (!session && !mcp_trace).then_some("Select an exact session first")
            }
            keymap::id::TURN => (!history
                || !self
                    .history
                    .last()
                    .is_some_and(|view| view.page.ui.turn_available))
            .then_some("This page has no selectable recorded turn"),
            keymap::id::MCP_PAYLOAD => (!history
                || !self.history.last().is_some_and(|view| {
                    view.page
                        .operation_details
                        .iter()
                        .any(|entry| entry.kind == OperationDetailKind::Mcp)
                }))
            .then_some("No retained MCP payload on this page"),
            keymap::id::FILE_EDITS => (!history
                || !self.history.last().is_some_and(|view| {
                    view.page.reviewing()
                        || view.page.ui.in_turn
                        || view
                            .page
                            .operation_details
                            .iter()
                            .any(|entry| entry.kind == OperationDetailKind::Edit)
                }))
            .then_some("No retained file edit in this context"),
            keymap::id::OLDER_PAGE => {
                let more = self
                    .history
                    .last()
                    .is_some_and(|view| view.page.ui.older_cursor().is_some())
                    || self
                        .agents
                        .catalog
                        .as_ref()
                        .is_some_and(|catalog| catalog.older.is_some());
                (!more).then_some("No older retained page")
            }
            keymap::id::NEWER_PAGE => {
                let more = self
                    .history
                    .last()
                    .is_some_and(|view| !view.newer.is_empty())
                    || !self.newer_sessions.is_empty();
                (!more).then_some("No newer loaded page")
            }
            keymap::id::LATEST_PAGE => (!history && self.agents.catalog.as_ref().is_none())
                .then_some("No loaded page to refresh"),
            keymap::id::COPY | keymap::id::EXPORT => {
                (!loaded).then_some("No loaded metadata view in this focus")
            }
            keymap::id::ATTENTION => (!catalog_ready).then_some("No session page is loaded"),
            keymap::id::ROSTER_LOCATE => self
                .agents
                .current()
                .and_then(locatable_request)
                .is_none()
                .then_some("No supported main-session request to locate"),
            keymap::id::MARK_SEEN => {
                let pending = self
                    .agents
                    .current()
                    .is_some_and(|row| row.pending_requests.iter().any(|request| !request.seen));
                (!pending).then_some("No current pending request for the selected session")
            }
            keymap::id::REVIEW_FILTER
            | keymap::id::GROUP
            | keymap::id::TREE
            | keymap::id::RESET
            | keymap::id::HOST_NOW => (!catalog_ready).then_some("No session page is loaded"),
            keymap::id::OVERVIEW
            | keymap::id::SESSION_ACTIVITY
            | keymap::id::SESSION_CHANGES
            | keymap::id::SESSION_PERMISSIONS
            | keymap::id::SESSION_USAGE
            | keymap::id::SESSION_METRICS => (!session).then_some("Select an exact session first"),
            keymap::id::INSPECTOR_MODE => (!matches!(
                self.history.last().map(|view| &view.selection),
                Some(HistorySelection::Session(_, _))
            ))
            .then_some("Open a session inspector first"),
            keymap::id::REVIEW_REFRESH
            | keymap::id::REVIEW_CONTROLS
            | keymap::id::REVIEW_SAVE_TASK
            | keymap::id::REVIEW_EXCERPT
            | keymap::id::REVIEW_DRAFT
            | keymap::id::REVIEW_GIT
            | keymap::id::REVIEW_MAP => {
                (!self.review_controls_focused()).then_some("Open a session or turn Review first")
            }
            keymap::id::WORKFLOW_INCIDENTS => (self.work.is_some()
                && !self.work.as_ref().is_some_and(Workbench::workflow_visible))
            .then_some("Open the Workflow inbox first"),
            keymap::id::WORKFLOW_SEEN
            | keymap::id::WORKFLOW_LOCATE
            | keymap::id::WORKFLOW_RESUME
            | keymap::id::WORKFLOW_RETRY
            | keymap::id::WORKFLOW_SETTINGS => {
                (!self.work.as_ref().is_some_and(Workbench::workflow_visible))
                    .then_some("Open the Workflow inbox first")
            }
            keymap::id::TASK_DECISION_ADD | keymap::id::TASK_DECISION_SUPERSEDE => {
                (!self.work.as_ref().is_some_and(Workbench::decisions_visible))
                    .then_some("Open the task Decisions chooser first")
            }
            keymap::id::TASK_BRIEF | keymap::id::TASK_DECISIONS => {
                (!self.work.as_ref().is_some_and(Workbench::tasks_visible))
                    .then_some("Open Saved tasks first")
            }
            keymap::id::HANDOFF_COPY => (!self
                .work
                .as_ref()
                .is_some_and(Workbench::handoff_preview_visible))
            .then_some("Open a Handoff preview first"),
            keymap::id::HANDOFF_PREVIEW => {
                (!self.work.as_ref().is_some_and(Workbench::handoffs_visible))
                    .then_some("Open Handoffs first")
            }
            keymap::id::TASK_SEARCH => (self.work.is_some()
                && !self.work.as_ref().is_some_and(Workbench::tasks_visible))
            .then_some("Open Saved tasks first"),
            keymap::id::PROMPT_EARLIER_PAGE => self
                .prompt_cursor
                .is_none()
                .then_some("No earlier requests in the retained window"),
            keymap::id::PROMPT_MAIN_SESSION => self
                .prompt_nav
                .as_ref()
                .is_none_or(|nav| nav.scope().main_session.is_none())
                .then_some("No verified main-session navigation capability"),
            keymap::id::PROMPT_RETRY => self
                .prompt_nav
                .as_ref()
                .is_none_or(|nav| !nav.retry_available())
                .then_some("No failed prompt load to retry"),
            keymap::id::PROMPT_READ
            | keymap::id::PROMPT_OLDER
            | keymap::id::PROMPT_NEWER
            | keymap::id::PROMPT_LATEST
            | keymap::id::PROMPT_PRESENTATION
            | keymap::id::PROMPT_BACK => {
                (self.prompt_nav.is_none()).then_some("Open the inspector Prompts section first")
            }
            keymap::id::EVIDENCE_FILTER
            | keymap::id::EVIDENCE_HOME_END
            | keymap::id::EVIDENCE_PAGE => {
                (!history).then_some("Open a retained evidence page first")
            }
            keymap::id::COMMAND_PAYLOAD => (!history
                || !self.history.last().is_some_and(|view| {
                    view.page
                        .operation_details
                        .iter()
                        .any(|entry| entry.kind == OperationDetailKind::Command)
                }))
            .then_some("No recorded command detail on this page"),
            keymap::id::WORK_LOG_KIND | keymap::id::WORK_LOG_WORKER => (!history
                || !self
                    .history
                    .last()
                    .is_some_and(|view| view.page.ui.work_log_available()))
            .then_some("Open the work log first"),
            keymap::id::WORK_LOG_REFERENCES => (!history
                || !self.history.last_mut().is_some_and(|view| {
                    view.page.ui.selected_evidence_has_references()
                        || view.page.ui.work_log_available()
                        || (matches!(
                            view.selection,
                            HistorySelection::Session(_, SessionView::Details)
                        ) && view.page.session_references.is_some())
                        || view
                            .page
                            .active_findings()
                            .and_then(|browser| browser.inspected_occurrence())
                            .is_some()
                }))
            .then_some("No references for the selected row"),
            keymap::id::ACTIVITY_REQUESTS => self
                .history
                .last()
                .is_none_or(|view| !view.page.ui.activity_requests_available())
                .then_some("Select the Activity pane first"),
            keymap::id::SEARCH => {
                let focus = self.focus();
                if focus.text_entry() || focus.chooser() {
                    Some("A text or chooser control owns this key")
                } else if self.search_available() {
                    None
                } else if self.history.is_empty() {
                    Some("No session page is loaded")
                } else {
                    Some("No list search on this screen")
                }
            }
            keymap::id::INSPECT if self.request_detail.is_some() => {
                Some("Already inspecting a request")
            }
            keymap::id::INSPECT if self.work.as_ref().is_some_and(Workbench::can_open_request) => {
                None
            }
            keymap::id::INSPECT if !history && self.home.active && self.work.is_none() => self
                .agents
                .home_sections
                .rows()
                .next()
                .is_none()
                .then_some("No selection to inspect"),
            keymap::id::INSPECT => {
                (!history && !self.agents.show_more_selected && self.agents.current().is_none())
                    .then_some("No selection to inspect")
            }
            keymap::id::BACK => (!history
                && self.work.is_none()
                && self.investigation.is_none()
                && self.request_detail.is_none())
            .then_some("Already at the cockpit root"),
            _ => None,
        }
    }

    fn command_state(&mut self, id: &str) -> decision_commands::CommandState {
        if id == keymap::id::TASK_DECISION_SUPERSEDE && self.empty_decisions() {
            decision_commands::CommandState::Hidden
        } else if let Some(reason) = self.action_unavailable(id) {
            decision_commands::CommandState::Disabled(reason)
        } else {
            decision_commands::CommandState::Enabled
        }
    }

    fn palette_entries(&mut self) -> Vec<palette::Entry> {
        let tracing_available = self.tracing_available;
        let context = self.context();
        let paused = self.agents.paused;
        let model = decision_commands::CommandModel::new(context, |id| self.command_state(id));
        let mut entries = model.palette_entries_with(
            |command| {
                if command.id() == keymap::id::LIVE_PAUSE && paused {
                    "Resume live updates".to_owned()
                } else {
                    command.label().to_owned()
                }
            },
            tracing_available.then(|| {
                palette::Entry::command(
                    "manage-local-tracing",
                    "Manage local tracing",
                    "Choose which harnesses export local traces and metrics",
                    "Settings",
                )
            }),
        );
        if context == keymap::Context::CommandCenter {
            for id in [keymap::id::TASK_SEARCH, keymap::id::WORKFLOW_INCIDENTS] {
                if let Some(action) = keymap::find_action(id)
                    && !entries.iter().any(|entry| entry.key == id)
                {
                    entries.push(match self.command_state(id) {
                        decision_commands::CommandState::Enabled => palette::Entry::command(
                            id,
                            action.label,
                            action.detail,
                            action.group.label(),
                        ),
                        decision_commands::CommandState::Disabled(reason) => {
                            palette::Entry::unavailable(
                                id,
                                action.label,
                                reason,
                                action.group.label(),
                            )
                        }
                        decision_commands::CommandState::Hidden => continue,
                    });
                }
            }
        }
        entries
    }

    fn open_palette(&mut self) {
        let entries = self.palette_entries();
        self.palette.open_commands(entries);
        self.message = None;
    }

    fn open_session_chooser(&mut self) {
        let Some(catalog) = self.agents.catalog.as_ref() else {
            self.message = Some("No session page is loaded".into());
            return;
        };
        let mut groups: HashMap<(String, String), usize> = HashMap::new();
        for row in &catalog.sessions {
            let key = (
                self.agents.catalog_labels.session_name(row).into_owned(),
                command_center::project(row).to_owned(),
            );
            *groups.entry(key).or_default() += 1;
        }
        let selected_key = self.agents.session_scope.as_ref().and_then(|scope| {
            catalog
                .sessions
                .iter()
                .find(|row| session_key(row) == *scope)
                .map(session_choice_key)
        });
        let mut entries = vec![palette::Entry::command(
            "session|all",
            "All sessions",
            "Clear only the session filter",
            "SESSIONS",
        )];
        let mut label_counts: HashMap<String, usize> = HashMap::new();
        for row in &catalog.sessions {
            let group = (
                self.agents.catalog_labels.session_name(row).into_owned(),
                command_center::project(row).to_owned(),
            );
            let collision = groups.get(&group).copied().unwrap_or(0) > 1;
            let mut label = session_choice_label(&self.agents.catalog_labels, row, collision, None);
            if collision {
                let count = label_counts.entry(label.clone()).or_insert(0);
                *count += 1;
                if *count > 1 {
                    label =
                        session_choice_label(&self.agents.catalog_labels, row, true, Some(*count));
                }
            }
            entries.push(palette::Entry::command(
                session_choice_key(row),
                label,
                session_choice_detail(&self.agents.catalog_labels, row),
                "SESSIONS",
            ));
        }
        self.palette.open_sessions(entries);
        if let Some(key) = selected_key {
            self.palette.select_key(&key);
        }
        self.message = None;
    }

    fn choose_session(&mut self, choice: &str) {
        let before = self.agents.current().map(session_key);
        if choice == "session|all" {
            self.agents.session_scope = None;
            self.agents.subtree_scope = false;
            let identity = before.clone();
            self.agents.apply_filters(identity.as_ref());
            self.roster_selection_changed(before, self.agents.current().map(session_key));
            self.message = Some("Agent scope cleared · other filters kept".into());
            return;
        }
        let Some(row) = self.agents.catalog.as_ref().and_then(|catalog| {
            catalog
                .sessions
                .iter()
                .find(|row| session_choice_key(row) == choice)
        }) else {
            self.message =
                Some("That session is no longer available. Choose another session.".into());
            return;
        };
        let identity = session_key(row);
        self.agents.session_scope = Some(identity.clone());
        self.agents.subtree_scope = false;
        self.agents.apply_filters(Some(&identity));
        self.roster_selection_changed(before, self.agents.current().map(session_key));
        if self.agents.visible.is_empty() {
            self.message =
                Some("Chosen agent hidden by another roster filter · a resets all".into());
        } else if self.agents.lost_selection {
            self.message =
                Some("The chosen session left the current page · kept the nearest row".into());
        } else {
            self.message = Some(format!(
                "Session scope · {}",
                self.agents
                    .current()
                    .map(|row| visible_text(&self.agents.catalog_labels.session_name(row)))
                    .unwrap_or_else(|| "selected session".into())
            ));
        }
    }

    fn set_time_scope(&mut self, scope: TimeScope) {
        let before = self.agents.current().map(session_key);
        let identity = before.clone();
        self.agents.time_scope = scope;
        self.agents.apply_filters(identity.as_ref());
        self.roster_selection_changed(before, self.agents.current().map(session_key));
        self.message = None;
    }

    fn set_filter(&mut self, filter: Filter) {
        if self.agents.filter != filter {
            let before = self.agents.current().map(session_key);
            let identity = before.clone();
            self.agents.filter = filter;
            self.agents.apply_filters(identity.as_ref());
            self.roster_selection_changed(before, self.agents.current().map(session_key));
            self.message = None;
        }
    }

    fn toggle_failed_runs(&mut self) {
        let before = self.agents.current().map(session_key);
        let identity = before.clone();
        self.agents.failed_runs_only = !self.agents.failed_runs_only;
        self.agents.apply_filters(identity.as_ref());
        self.roster_selection_changed(before, self.agents.current().map(session_key));
        self.message = None;
    }

    fn toggle_subtree(&mut self) {
        if self.agents.session_scope.is_none() {
            self.message = Some("Choose an agent session before selecting a subtree scope".into());
            return;
        }
        let before = self.agents.current().map(session_key);
        let identity = before.clone();
        self.agents.subtree_scope = !self.agents.subtree_scope;
        self.agents.apply_filters(identity.as_ref());
        self.roster_selection_changed(before, self.agents.current().map(session_key));
        let mut message = if self.agents.subtree_scope {
            "Evidence scope: exact agent + confirmed delegated descendants".to_owned()
        } else {
            "Evidence scope: exact agent only".to_owned()
        };
        if self.agents.subtree_unsupported > 0 {
            message.push_str(&format!(
                " · {} unconfirmed relationship{} excluded",
                self.agents.subtree_unsupported,
                if self.agents.subtree_unsupported == 1 {
                    ""
                } else {
                    "s"
                }
            ));
        }
        if self.agents.subtree_outside_page > 0 {
            message.push_str(&format!(
                " · {} delegated parent{} outside this page",
                self.agents.subtree_outside_page,
                if self.agents.subtree_outside_page == 1 {
                    ""
                } else {
                    "s"
                }
            ));
        }
        self.message = Some(message);
    }

    fn refresh_current(&mut self, sender: &mpsc::Sender<WorkspaceRequest>) {
        if self.work.is_some() {
            let _ = self.key(
                sender,
                event::KeyEvent::new(KeyCode::Char('R'), KeyModifiers::NONE),
            );
        } else if !self.history.is_empty() {
            let selection = self
                .history
                .last()
                .expect("history exists")
                .selection
                .clone();
            self.request(
                sender,
                self.history_request(selection, None),
                Change::LatestHistory,
            );
        } else {
            self.request(
                sender,
                WorkspaceRequest::Sessions(None),
                Change::RefreshSessions,
            );
        }
    }

    fn run_action(&mut self, sender: &mpsc::Sender<WorkspaceRequest>, id: &str) -> bool {
        self.palette.close();
        if let Some(reason) = self.action_unavailable(id) {
            self.message = Some(reason.into());
            return false;
        }
        if id.starts_with("session|") {
            // Picking an owner changes the roster, not the currently open evidence query.
            // Wait for confirmation before leaving the calling view; Esc stays there.
            self.work = None;
            self.navigate(sender, Destination::Agents);
            self.choose_session(id);
            return false;
        }
        match id {
            keymap::id::PALETTE => self.open_palette(),
            keymap::id::THEMES => self.theme_request = true,
            "manage-local-tracing" if self.tracing_available => self.tracing_request = true,
            keymap::id::HELP => self.open_help(),
            keymap::id::GO_HOME => self.switch_view(sender, Destination::Home),
            keymap::id::GO_AGENTS => self.switch_view(sender, Destination::Agents),
            keymap::id::GO_ACTIVITY => self.switch_view(sender, Destination::Activity),
            keymap::id::GO_INSPECT => self.open_inspect_picker(),
            keymap::id::GO_MCP => self.switch_view(sender, Destination::Mcp),
            keymap::id::GO_TRACES => self.switch_view(sender, Destination::Traces),
            keymap::id::GO_HOST => self.switch_view(sender, Destination::Host),
            keymap::id::GO_METRICS => self.switch_view(sender, Destination::Metrics),
            keymap::id::GO_FINDINGS => self.switch_view(sender, Destination::Findings),
            keymap::id::GO_OPERATIONS => self.switch_view(sender, Destination::Operations),
            keymap::id::GO_USAGE => self.switch_view(sender, Destination::Usage),
            keymap::id::SESSION_CHOOSER => self.open_session_chooser(),
            keymap::id::SCOPE_TODAY => return self.send_key(sender, plain_key('T')),
            keymap::id::SCOPE_HISTORY => return self.send_key(sender, plain_key('O')),
            keymap::id::FAILED_RUNS => return self.send_key(sender, plain_key('E')),
            keymap::id::RECORDED_FAILURES => {
                return self.send_key(sender, plain_key(keymap::RECORDED_FAILURES_KEY));
            }
            keymap::id::SESSION_SUBTREE => return self.send_key(sender, plain_key('S')),
            keymap::id::SCOPE_SELECTED => {
                let turn = self.history.last().and_then(|view| match &view.selection {
                    HistorySelection::Turn(turn) => Some(turn.clone()),
                    _ => None,
                });
                if let Some(turn) = turn {
                    let selection = HistorySelection::Turn(turn);
                    self.open(sender, selection);
                } else if let Some(session) = self.selected_session().cloned() {
                    self.select_session_mode(sender, session, SessionView::Activity);
                } else {
                    self.navigate(sender, Destination::Activity);
                }
            }
            keymap::id::SCOPE_ALL => self.navigate(sender, Destination::Activity),
            keymap::id::LIVE_PAUSE => self.toggle_pause(),
            keymap::id::LIVE_REFRESH | keymap::id::RETRY_CONNECTION => self.refresh_current(sender),
            keymap::id::DIAGNOSTICS => self.open_collection_diagnostics(),
            keymap::id::HISTORY_FAILURES => {
                self.open_investigation(sender, InvestigationKind::Failures)
            }
            keymap::id::HISTORY_INSTRUCTIONS => {
                self.open_investigation(sender, InvestigationKind::Instruction)
            }
            keymap::id::HISTORY_PATHS => self.open_investigation(sender, InvestigationKind::Path),
            keymap::id::HISTORY_COMMANDS => {
                self.open_investigation(sender, InvestigationKind::Command)
            }
            keymap::id::HISTORY_FAILED_COMMAND => {
                self.open_investigation(sender, InvestigationKind::FailedCommand)
            }
            keymap::id::REVIEW => {
                let selection = match self.history.last().map(|view| &view.selection) {
                    Some(HistorySelection::Session(session, _)) => Some(HistorySelection::Session(
                        session.clone(),
                        SessionView::Review,
                    )),
                    Some(HistorySelection::Turn(turn)) => {
                        Some(HistorySelection::TurnReview(Box::new(turn.clone())))
                    }
                    Some(_) => None,
                    None => self
                        .agents
                        .current()
                        .cloned()
                        .map(|session| HistorySelection::Session(session, SessionView::Review)),
                };
                if let Some(selection) = selection {
                    self.message = None;
                    self.open(sender, selection);
                } else {
                    self.message = Some("Select an exact session or turn first".into());
                }
            }
            keymap::id::REVIEW_REFRESH => return self.send_key(sender, plain_key('R')),
            keymap::id::REVIEW_CONTROLS => {
                if let Some(view) = self.history.last_mut()
                    && (view.page.reviewing()
                        || matches!(view.selection, HistorySelection::TurnReview(_)))
                {
                    view.page.review_control = Some(0);
                    self.message = Some(format!(
                        "Review controls · {} · Tab moves · Enter activates",
                        REVIEW_CONTROLS[0].0
                    ));
                } else {
                    self.message = Some("Open a Review to use its control order".into());
                }
            }
            keymap::id::REVIEW_SAVE_TASK => {
                if let Some(quit) = self.review_io_key(sender, plain_key('s')) {
                    return quit;
                }
                self.message = Some("Open a session or turn Review first".into());
            }
            keymap::id::REVIEW_EXCERPT => return self.send_key(sender, plain_key('o')),
            keymap::id::REVIEW_DRAFT => {
                if let Some(quit) = self.review_io_key(sender, plain_key('d')) {
                    return quit;
                }
                self.message = Some("Open a session or turn Review first".into());
            }
            keymap::id::REVIEW_GIT => return self.send_key(sender, plain_key('g')),
            keymap::id::REVIEW_MAP => return self.send_key(sender, plain_key('m')),
            keymap::id::WORKFLOW_INCIDENTS => {
                if self.work.is_some() {
                    return self.send_key(sender, plain_code(KeyCode::Tab));
                }
                self.request(
                    sender,
                    WorkspaceRequest::Work(WorkCommand::WorkflowAlerts),
                    Change::Work(None),
                );
            }
            keymap::id::WORKFLOW_SEEN => return self.send_key(sender, plain_key('r')),
            keymap::id::ROSTER_LOCATE => return self.send_key(sender, plain_key('L')),
            keymap::id::WORKFLOW_LOCATE => return self.send_key(sender, plain_key('l')),
            keymap::id::WORKFLOW_RESUME => return self.send_key(sender, plain_key('c')),
            keymap::id::WORKFLOW_RETRY => return self.send_key(sender, plain_key('T')),
            keymap::id::WORKFLOW_SETTINGS => return self.send_key(sender, plain_key('S')),
            keymap::id::STORAGE_SETTINGS => {
                self.request(
                    sender,
                    WorkspaceRequest::Work(WorkCommand::StorageSettings(StorageSettingsQuery {
                        scope: None,
                        expected_policy: None,
                        expected_saved_preferences: None,
                    })),
                    Change::Work(None),
                );
                return false;
            }
            keymap::id::TASK_SEARCH => {
                if self.work.is_some() {
                    return self.send_key(sender, plain_key('/'));
                }
                self.pending_task_search = true;
                self.request(
                    sender,
                    WorkspaceRequest::Work(WorkCommand::Tasks(None)),
                    Change::Work(None),
                );
            }
            keymap::id::TASK_BRIEF => return self.send_key(sender, plain_key('p')),
            keymap::id::TASK_DECISIONS => return self.send_key(sender, plain_key('v')),
            keymap::id::TASK_DECISION_ADD => return self.send_key(sender, plain_key('n')),
            keymap::id::TASK_DECISION_SUPERSEDE => return self.send_key(sender, plain_key('s')),
            keymap::id::HANDOFF_PREVIEW => return self.send_key(sender, plain_key('x')),
            keymap::id::HANDOFF_COPY => return self.send_key(sender, plain_key('c')),
            keymap::id::EVIDENCE_FILTER => return self.send_key(sender, plain_key('/')),
            keymap::id::ACTIVITY_REQUESTS => return self.send_key(sender, plain_key('F')),
            keymap::id::COMMAND_PAYLOAD => return self.send_key(sender, plain_key('C')),
            keymap::id::WORK_LOG_KIND => return self.send_key(sender, plain_key('f')),
            keymap::id::WORK_LOG_REFERENCES => return self.send_key(sender, plain_key('#')),
            keymap::id::WORK_LOG_WORKER => return self.send_key(sender, plain_key('W')),
            keymap::id::EVIDENCE_HOME_END => {
                return self.send_key(sender, plain_code(KeyCode::Home));
            }
            keymap::id::EVIDENCE_PAGE => {
                return self.send_key(sender, plain_code(KeyCode::PageDown));
            }
            keymap::id::PROMPT_READ => {
                return self.send_key(sender, plain_code(KeyCode::Enter));
            }
            keymap::id::PROMPT_OLDER => {
                return self.send_key(sender, plain_code(keymap::NEWER));
            }
            keymap::id::PROMPT_NEWER => {
                return self.send_key(sender, plain_code(keymap::OLDER));
            }
            keymap::id::PROMPT_LATEST => return self.send_key(sender, plain_code(keymap::LATEST)),
            keymap::id::PROMPT_PRESENTATION => return self.send_key(sender, plain_key('z')),
            keymap::id::PROMPT_BACK => return self.send_key(sender, plain_code(KeyCode::Esc)),
            keymap::id::PROMPT_MAIN_SESSION => return self.send_key(sender, plain_key('m')),
            keymap::id::PROMPT_EARLIER_PAGE => {
                return self.send_key(sender, plain_code(KeyCode::PageUp));
            }
            keymap::id::PROMPT_RETRY => return self.send_key(sender, plain_key('R')),
            keymap::id::PROMPTS => {
                if let Some(anchor) = self.current_anchor() {
                    self.message = None;
                    self.open_prompts(sender, anchor);
                } else {
                    self.message = Some("Select an exact session or turn first".into());
                }
            }
            keymap::id::TRACES => return self.send_key(sender, plain_key('t')),
            keymap::id::TURN => return self.send_key(sender, plain_key('T')),
            keymap::id::MCP_PAYLOAD => return self.send_key(sender, plain_key('M')),
            keymap::id::FILE_EDITS => return self.send_key(sender, plain_key('e')),
            keymap::id::REVIEW_NOTES => return self.send_key(sender, plain_key('n')),
            keymap::id::OLDER_PAGE => return self.send_key(sender, plain_code(keymap::OLDER)),
            keymap::id::NEWER_PAGE => return self.send_key(sender, plain_code(keymap::NEWER)),
            keymap::id::LATEST_PAGE => return self.send_key(sender, plain_code(keymap::LATEST)),
            keymap::id::COPY => return self.send_key(sender, plain_key('c')),
            keymap::id::EXPORT => return self.send_key(sender, plain_key('x')),
            keymap::id::INTERNAL_REVIEWS => return self.send_key(sender, plain_key('v')),
            keymap::id::WORKFLOW => {
                let anchor = self
                    .history
                    .last()
                    .and_then(|view| match &view.selection {
                        HistorySelection::Session(session, _) => Some(WorkAnchor::from(session)),
                        _ => None,
                    })
                    .or_else(|| self.agents.current().map(WorkAnchor::from));
                self.message = None;
                self.request(
                    sender,
                    WorkspaceRequest::Work(WorkCommand::Workflow),
                    Change::Work(anchor),
                );
            }
            keymap::id::TASKS => {
                let anchor = self
                    .history
                    .last()
                    .and_then(|view| match &view.selection {
                        HistorySelection::Session(session, _) => Some(WorkAnchor::from(session)),
                        _ => None,
                    })
                    .or_else(|| self.agents.current().map(WorkAnchor::from));
                self.message = None;
                self.request(
                    sender,
                    WorkspaceRequest::Work(WorkCommand::Tasks(None)),
                    Change::Work(anchor),
                );
            }
            keymap::id::ATTENTION => {
                self.navigate(sender, Destination::Agents);
                return self.send_key(sender, plain_key('!'));
            }
            keymap::id::MARK_SEEN => return self.send_key(sender, plain_key('X')),
            keymap::id::REVIEW_FILTER => return self.send_key(sender, plain_key('Y')),
            keymap::id::GROUP => return self.send_key(sender, plain_key('G')),
            keymap::id::TREE => return self.send_key(sender, plain_key('f')),
            keymap::id::RESET => return self.send_key(sender, plain_key('a')),
            keymap::id::OVERVIEW => {
                return self.open_primary_session_view(sender, SessionView::Overview, "Overview");
            }
            keymap::id::REPLY => {
                if let Some(entry) = self.current_reply_entry() {
                    if self.pending.is_some() {
                        self.message = Some("Wait for the current read to finish".into());
                    } else {
                        self.message = None;
                        self.open_reply(sender, entry);
                    }
                } else {
                    self.message = Some("No visible agent reply for this selection".into());
                }
            }
            keymap::id::MANAGE_REPLY_ACCESS => {
                if let Some(access) = self.current_overview_access() {
                    self.message = None;
                    self.assistant_access.open_review(access);
                } else {
                    self.message = Some("Reply access is unavailable for this selection".into());
                }
            }
            keymap::id::MARK_REVIEWED => {
                if let Some(session) = self.selected_session().cloned() {
                    if session.reviewed {
                        self.message =
                            Some("Review is already acknowledged for this exact version".into());
                    } else if !crate::reviewed::can_mark_reviewed(&session) {
                        self.message = Some("Selected work is not awaiting review".into());
                    } else {
                        self.message = None;
                        self.request(
                            sender,
                            WorkspaceRequest::MarkReviewed(session.clone()),
                            Change::MarkReviewed(session),
                        );
                    }
                } else {
                    self.message = Some("Select an exact session first".into());
                }
            }
            keymap::id::SESSION_ACTIVITY => {
                return self.open_primary_session_view(sender, SessionView::Activity, "Activity");
            }
            keymap::id::SESSION_CHANGES => {
                return self.open_primary_session_view(sender, SessionView::Changes, "Changes");
            }
            keymap::id::SESSION_USAGE => {
                return self.open_primary_session_view(sender, SessionView::Usage, "Usage");
            }
            keymap::id::SESSION_METRICS => {
                return self.open_primary_session_view(sender, SessionView::Metrics, "Metrics");
            }
            keymap::id::SESSION_PERMISSIONS => {
                return self.open_primary_session_view(
                    sender,
                    SessionView::Permissions,
                    "Permissions",
                );
            }
            keymap::id::HOST_NOW => return self.send_key(sender, plain_key('H')),
            keymap::id::INSPECTOR_MODE => return self.send_key(sender, plain_key('m')),
            keymap::id::INSPECTOR_SECTIONS => self.move_inspector_tab(sender, true),
            keymap::id::SEARCH => return self.send_key(sender, plain_key('/')),
            keymap::id::INSPECT => return self.send_key(sender, plain_code(KeyCode::Enter)),
            keymap::id::BACK => return self.send_key(sender, plain_code(KeyCode::Esc)),
            keymap::id::QUIT => return true,
            _ => {}
        }
        false
    }

    fn send_key(&mut self, sender: &mpsc::Sender<WorkspaceRequest>, key: event::KeyEvent) -> bool {
        let previous = self.suppress_registry;
        self.suppress_registry = true;
        let quit = self.key(sender, key);
        self.suppress_registry = previous;
        quit
    }

    /// Resolve an advertised key through the one keyboard registry before
    /// legacy view-specific handlers. Structural navigation/layer keys keep
    /// their existing handlers; unavailable actions explain themselves.
    fn registered_action_key(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        key: event::KeyEvent,
    ) -> Option<bool> {
        let context = self.context();
        let plain_code = keymap::plain(key).unwrap_or(KeyCode::Null);
        // The findings browser and the selected MCP call own `s` / `t` for
        // their exact source and linked-trace routes before shell actions.
        if self
            .history
            .last_mut()
            .is_some_and(|view| match plain_code {
                KeyCode::Char('s') => view
                    .page
                    .active_findings()
                    .and_then(|browser| browser.inspected_occurrence())
                    .is_some(),
                KeyCode::Char('t') => view
                    .page
                    .operation_table
                    .active(&view.page.ui)
                    .and_then(|table| table.selected_row())
                    .is_some_and(|row| row.mcp_event.is_some()),
                _ => false,
            })
        {
            return None;
        }
        let Some(action) = keymap::action_for_key(context, key) else {
            let code = keymap::plain(key).unwrap_or(KeyCode::Null);
            let message = match (context, code) {
                (_, KeyCode::Char('r'))
                    if matches!(
                        context,
                        keymap::Context::CommandCenter
                            | keymap::Context::Review
                            | keymap::Context::Activity
                            | keymap::Context::Changes
                            | keymap::Context::Evidence
                    ) =>
                {
                    Some(
                        "Agent reply is opened from the session Overview when a reply is available",
                    )
                }
                (_, KeyCode::Char('a'))
                    if matches!(
                        context,
                        keymap::Context::Review
                            | keymap::Context::Activity
                            | keymap::Context::Changes
                            | keymap::Context::Evidence
                    ) =>
                {
                    Some("Reply access is managed from the session Overview")
                }
                (_, KeyCode::Char('/'))
                    if matches!(
                        context,
                        keymap::Context::Overview
                            | keymap::Context::Review
                            | keymap::Context::Activity
                            | keymap::Context::Changes
                            | keymap::Context::Evidence
                    ) =>
                {
                    Some("No list search on this screen")
                }
                _ => None,
            };
            if let Some(message) = message {
                self.message = Some(message.into());
                return Some(false);
            }
            return None;
        };
        if action.id == keymap::id::SEARCH {
            if let Some(reason) = self.action_unavailable(action.id) {
                self.message = Some(reason.into());
                return Some(false);
            }
            return None;
        }
        if matches!(
            action.id,
            keymap::id::MOVE
                | keymap::id::BACK
                | keymap::id::INSPECT
                | keymap::id::QUIT
                | keymap::id::THEMES
                | keymap::id::HELP
                | keymap::id::PALETTE
                | keymap::id::INSPECTOR_SECTIONS
                | keymap::id::REVIEW_CONTROLS
                | keymap::id::FAMILY
        ) {
            return None;
        }
        if matches!(keymap::plain(key), Some(KeyCode::Char(' ')))
            && self.review_controls_focused()
            && self
                .history
                .last()
                .is_some_and(|view| view.page.review_control.is_some())
        {
            return None;
        }
        if let Some(reason) = self.action_unavailable(action.id) {
            self.message = Some(reason.into());
            return Some(false);
        }
        Some(self.run_action(sender, action.id))
    }

    fn agent_key(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        event: event::KeyEvent,
    ) -> bool {
        let key = keymap::plain(event).unwrap_or(KeyCode::Null);
        if self.agents.editing {
            let before = self.agents.current().map(session_key);
            let identity = before.clone();
            match key {
                KeyCode::Enter | KeyCode::Esc => self.agents.editing = false,
                KeyCode::Char(c)
                    if !c.is_control() && self.agents.search.len() + c.len_utf8() <= 128 =>
                {
                    self.agents.search.push(c)
                }
                KeyCode::Backspace => {
                    self.agents.search.pop();
                }
                _ => return false,
            }
            self.agents.apply_filters(identity.as_ref());
            self.roster_selection_changed(before, self.agents.current().map(session_key));
            return false;
        }
        if key == KeyCode::Char(keymap::RECORDED_FAILURES_KEY) {
            self.open_recorded_failures(sender);
            return false;
        }
        self.agents.wheel_scrolling = false;
        if event.modifiers == KeyModifiers::ALT
            && matches!(event.code, KeyCode::Up | KeyCode::Down | KeyCode::Right)
        {
            let before = self.agents.current().map(session_key);
            self.agents.inspect_relative(event.code);
            self.roster_selection_changed(before, self.agents.current().map(session_key));
            return false;
        }
        if keymap::review(event) {
            if let Some(session) = self.agents.current().cloned() {
                self.open(
                    sender,
                    HistorySelection::Session(session, SessionView::Review),
                );
            }
            return false;
        }
        if let Some(destination) = keymap::destination(key) {
            self.switch_view(sender, destination);
            return false;
        }
        match key {
            KeyCode::Char('q') => return true,
            KeyCode::Esc if !self.agents.search.is_empty() => {
                let before = self.agents.current().map(session_key);
                let identity = before.clone();
                self.agents.search.clear();
                self.agents.apply_filters(identity.as_ref());
                self.roster_selection_changed(before, self.agents.current().map(session_key));
                self.message = None;
            }
            KeyCode::Esc if self.cancel_pending_read() => {
                self.message = None;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let before = self.agents.current().map(session_key);
                self.agents.move_selection(true);
                self.roster_selection_changed(before, self.agents.current().map(session_key));
            }
            KeyCode::Up | KeyCode::Char('k') => {
                let before = self.agents.current().map(session_key);
                self.agents.move_selection(false);
                self.roster_selection_changed(before, self.agents.current().map(session_key));
            }
            KeyCode::Char('/') => self.agents.editing = true,
            KeyCode::Char('f' | 'h') => {
                let before = self.agents.current().map(session_key);
                self.agents.toggle_tree();
                self.roster_selection_changed(before, self.agents.current().map(session_key));
            }
            KeyCode::Char('d' | 'D') => self.open_collection_diagnostics(),
            KeyCode::Char('G') => {
                let before = self.agents.current().map(session_key);
                let identity = before.clone();
                self.agents.grouping = self.agents.grouping.next();
                self.agents.apply_filters(identity.as_ref());
                self.roster_selection_changed(before, self.agents.current().map(session_key));
            }
            KeyCode::Left => {
                let before = self.agents.current().map(session_key);
                self.agents.expand(false);
                self.roster_selection_changed(before, self.agents.current().map(session_key));
            }
            KeyCode::Right => {
                let before = self.agents.current().map(session_key);
                self.agents.expand(true);
                self.roster_selection_changed(before, self.agents.current().map(session_key));
            }
            KeyCode::Char('!') => self.set_filter(Filter::Attention),
            KeyCode::Char('a') => {
                let before = self.agents.current().map(session_key);
                let identity = before.clone();
                self.agents.search.clear();
                self.agents.filter = Filter::All;
                self.agents.time_scope = TimeScope::History;
                self.agents.failed_runs_only = false;
                self.agents.session_scope = None;
                self.agents.subtree_scope = false;
                self.agents.apply_filters(identity.as_ref());
                self.roster_selection_changed(before, self.agents.current().map(session_key));
                self.message = None;
            }
            KeyCode::Char('T') => self.set_time_scope(TimeScope::Today),
            KeyCode::Char('O') => self.set_time_scope(TimeScope::History),
            KeyCode::Char('E') => self.toggle_failed_runs(),
            KeyCode::Char('S') => self.toggle_subtree(),
            KeyCode::Char('Y') => self.set_filter(Filter::ToReview),
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Char('F') => {
                self.set_filter(if key == KeyCode::BackTab {
                    self.agents.filter.previous()
                } else {
                    self.agents.filter.next()
                });
            }
            KeyCode::Char('R') | keymap::LATEST => self.request(
                sender,
                WorkspaceRequest::Sessions(None),
                Change::RefreshSessions,
            ),
            KeyCode::Char('b' | 'w') => {
                let command = if key == KeyCode::Char('b') {
                    WorkCommand::Tasks(None)
                } else {
                    WorkCommand::Workflow
                };
                self.request(
                    sender,
                    WorkspaceRequest::Work(command),
                    Change::Work(self.agents.current().map(WorkAnchor::from)),
                );
            }
            KeyCode::Char('v') => self.toggle_review_visibility(sender),
            KeyCode::Char('X') => {
                if let Some(session) = self.agents.current().cloned() {
                    self.request(
                        sender,
                        WorkspaceRequest::Work(WorkCommand::SessionAttention(session)),
                        Change::Work(None),
                    );
                }
            }
            KeyCode::Char('L') => {
                if let Some(request) = self.agents.current().and_then(locatable_request) {
                    self.request(
                        sender,
                        WorkspaceRequest::Work(WorkCommand::Locate(request.clone())),
                        Change::Work(None),
                    );
                }
            }
            KeyCode::Char('p') => self.toggle_pause(),
            KeyCode::Char('P') => {
                if let Some(session) = self.agents.current() {
                    let anchor = WorkAnchor::from(session);
                    self.open_prompts(sender, anchor);
                }
            }
            KeyCode::Char('H') => self.request(
                sender,
                WorkspaceRequest::Work(WorkCommand::HostNow),
                Change::Work(None),
            ),
            KeyCode::Char('g' | 'U' | '8') => {
                let view = match key {
                    KeyCode::Char('U') => WorkspaceView::Usage,
                    KeyCode::Char('8') => WorkspaceView::Traces,
                    _ => WorkspaceView::Overview,
                };
                self.open(sender, HistorySelection::All(view));
            }
            KeyCode::Char(' ') if self.pending.is_none() => {
                if let Some(session) = self.agents.current().cloned()
                    && crate::reviewed::can_mark_reviewed(&session)
                {
                    self.request(
                        sender,
                        WorkspaceRequest::MarkReviewed(session.clone()),
                        Change::MarkReviewed(session),
                    );
                    if self.pending.is_some() {
                        self.message = Some("Marking reviewed…".into());
                    }
                } else if self.agents.current().is_some() {
                    self.message = Some("Selected work is not awaiting review".into());
                }
            }
            KeyCode::Enter if self.agents.show_more_selected => {
                if let Some(cursor) = self.agents.catalog.as_ref().and_then(|c| c.older.clone()) {
                    self.request(
                        sender,
                        WorkspaceRequest::Sessions(Some(cursor)),
                        Change::OlderSessions,
                    );
                }
            }
            KeyCode::Enter | KeyCode::Char('e' | 'm' | 'M' | 'A' | 's' | 'V' | 'u' | 'K' | 't') => {
                if let Some(session) = self.agents.current().cloned() {
                    let view = match key {
                        KeyCode::Char('A' | 's') => SessionView::Activity,
                        KeyCode::Char('V') => SessionView::Review,
                        KeyCode::Char('u') => SessionView::Usage,
                        KeyCode::Char('K') => SessionView::Metrics,
                        KeyCode::Char('t') => SessionView::Traces,
                        KeyCode::Char('M') => SessionView::Permissions,
                        _ => SessionView::Overview,
                    };
                    self.open(sender, HistorySelection::Session(session, view));
                }
            }
            keymap::OLDER => {
                if let Some(cursor) = self
                    .agents
                    .catalog
                    .as_ref()
                    .and_then(|catalog| catalog.older.clone())
                {
                    self.request(
                        sender,
                        WorkspaceRequest::Sessions(Some(cursor)),
                        Change::OlderSessions,
                    );
                }
            }
            keymap::NEWER if self.pending.is_none() => {
                if let Some(newer) = self.newer_sessions.pop_back() {
                    self.agents.update(newer);
                    // If the oldest cached page was dropped, a refresh still
                    // offers an explicit return to the live catalog.
                    self.browsing_older = !self.newer_sessions.is_empty();
                }
            }
            _ => {}
        }
        false
    }
}

fn push_cached<T>(cache: &mut VecDeque<T>, page: T) {
    if cache.len() == CACHE_LIMIT {
        cache.pop_front();
    }
    cache.push_back(page);
}

/// How the interactive workspace terminal loop ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkspaceExit {
    Closed,
    Signal(i32),
}

const PROMPT_RESULT_POLL: Duration = Duration::from_millis(1);
/// Avoid a redundant full-screen loading frame when the first prompt page
/// returns quickly; slow loads still show the placeholder after this delay.
const PROMPT_LOADING_RENDER_DELAY: Duration = Duration::from_millis(50);
/// Keep the reader shell and its prompt body as distinct rendered updates:
/// a fast cached reveal must not land in the same PTY burst as the shell that
/// announces the reader. Slow reveals are unaffected once this gap elapsed.
const PROMPT_BODY_RENDER_GAP: Duration = Duration::from_millis(16);

fn next_poll_wait(
    prompt_waiting: bool,
    waiting: bool,
    result_poll: Duration,
    idle_poll: Duration,
) -> Duration {
    if prompt_waiting {
        PROMPT_RESULT_POLL
    } else if waiting {
        result_poll
    } else {
        idle_poll
    }
}

fn prompt_body_wait(
    shell_frame: Option<Instant>,
    now: Instant,
    awaiting_body: bool,
) -> Option<Duration> {
    if !awaiting_body {
        return None;
    }
    let ready_at = shell_frame? + PROMPT_BODY_RENDER_GAP;
    (now < ready_at).then(|| ready_at.duration_since(now))
}

/// Run the interactive session workspace. All database and extension work
/// runs on the loader thread while the terminal handles input and resize.
pub fn run_workspace(
    load: impl FnMut(WorkspaceRequest) -> Result<WorkspaceResponse, String> + Send,
) -> io::Result<WorkspaceExit> {
    run_workspace_with_stop(load, Arc::new(AtomicBool::new(false)))
}

struct StopWorkspaceLoader<'a>(&'a AtomicBool);

impl Drop for StopWorkspaceLoader<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

fn load_workspace_requests(
    requests: mpsc::Receiver<WorkspaceRequest>,
    send: mpsc::Sender<Result<WorkspaceResponse, String>>,
    stop: &AtomicBool,
    mut load: impl FnMut(WorkspaceRequest) -> Result<WorkspaceResponse, String>,
) {
    while let Ok(request) = requests.recv() {
        if stop.load(Ordering::Acquire) || send.send(load(request)).is_err() {
            break;
        }
    }
}

/// Signal cancellation on terminal exit before waiting for the loader.
/// Long-running readers can observe the shared flag during a request.
pub fn run_workspace_with_stop(
    load: impl FnMut(WorkspaceRequest) -> Result<WorkspaceResponse, String> + Send,
    stop: Arc<AtomicBool>,
) -> io::Result<WorkspaceExit> {
    run_workspace_with_roster_signal(load, stop, None)
}

/// Run the workspace with an optional coalescing signal for durable history
/// changes. Periodic refresh remains the recovery path for missed notifications.
pub fn run_workspace_with_roster_signal(
    load: impl FnMut(WorkspaceRequest) -> Result<WorkspaceResponse, String> + Send,
    stop: Arc<AtomicBool>,
    roster_changed: Option<Arc<RosterWakeSignal>>,
) -> io::Result<WorkspaceExit> {
    run_workspace_internal(
        load,
        None,
        stop,
        roster_changed,
        WorkspaceSource::Live,
        WorkspaceControls::default(),
    )
}

type ReadLoader<'a> = Box<
    dyn FnMut(
            WorkspaceRequest,
            Arc<AtomicBool>,
            &mut dyn FnMut(WorkspaceResponse) -> bool,
        ) -> Result<WorkspaceResponse, String>
        + Send
        + 'a,
>;

type RefreshLoader<'a> = Box<
    dyn FnMut(
            WorkspaceRequest,
            Arc<AtomicBool>,
            &mut dyn FnMut(WorkspaceResponse) -> bool,
        ) -> Result<WorkspaceResponse, String>
        + Send
        + 'a,
>;

/// Run with independent connections for foreground reads and background roster
/// refresh. The read callbacks receive a request-local cancellation flag that
/// is set on replacement or terminal exit. The roster refresh can publish
/// a selectable page before returning enriched rows for the same snapshot.
/// Commands that may mutate state stay on the ordered `load` path.
pub fn run_workspace_with_readers(
    load: impl FnMut(WorkspaceRequest) -> Result<WorkspaceResponse, String> + Send,
    read: impl FnMut(WorkspaceRequest, Arc<AtomicBool>) -> Result<WorkspaceResponse, String> + Send,
    progressive_refresh: impl FnMut(
        WorkspaceRequest,
        Arc<AtomicBool>,
        &mut dyn FnMut(WorkspaceResponse) -> bool,
    ) -> Result<WorkspaceResponse, String>
    + Send,
    stop: Arc<AtomicBool>,
    roster_changed: Option<Arc<RosterWakeSignal>>,
    source: WorkspaceSource,
) -> io::Result<WorkspaceExit> {
    run_workspace_with_tracing(
        load,
        read,
        progressive_refresh,
        stop,
        roster_changed,
        source,
        WorkspaceControls::default(),
    )
}

#[derive(Default)]
pub struct WorkspaceControls<'a> {
    pub tracing: Option<Box<dyn crate::tracing_setup::Setup>>,
    pub backfill: Option<Box<dyn Fn(bool) -> BackfillProgress + Send + 'a>>,
    /// Allow the decision-first Home when the user explicitly sets
    /// `AGENTURM_DECISION_HOME=1`. Remote/legacy callers keep this false.
    /// Classic Agents remains the default for every other launch.
    pub decision_home: bool,
}

#[derive(Default)]
struct BackfillDisplay {
    progress: Mutex<BackfillProgress>,
    cancel: AtomicBool,
}

pub fn run_workspace_with_tracing(
    load: impl FnMut(WorkspaceRequest) -> Result<WorkspaceResponse, String> + Send,
    read: impl FnMut(WorkspaceRequest, Arc<AtomicBool>) -> Result<WorkspaceResponse, String> + Send,
    progressive_refresh: impl FnMut(
        WorkspaceRequest,
        Arc<AtomicBool>,
        &mut dyn FnMut(WorkspaceResponse) -> bool,
    ) -> Result<WorkspaceResponse, String>
    + Send,
    stop: Arc<AtomicBool>,
    roster_changed: Option<Arc<RosterWakeSignal>>,
    source: WorkspaceSource,
    controls: WorkspaceControls<'_>,
) -> io::Result<WorkspaceExit> {
    let mut read = read;
    run_workspace_internal(
        load,
        Some((
            Box::new(move |request, cancel, _publish| read(request, cancel)),
            Box::new(progressive_refresh),
        )),
        stop,
        roster_changed,
        source,
        controls,
    )
}

/// Run with progressive foreground and background readers. The foreground
/// lane may publish real first-paint progress before returning its final
/// response; stale progress is fenced by the UI ticket and generation checks.
pub fn run_workspace_with_progressive_tracing(
    load: impl FnMut(WorkspaceRequest) -> Result<WorkspaceResponse, String> + Send,
    read: impl FnMut(
        WorkspaceRequest,
        Arc<AtomicBool>,
        &mut dyn FnMut(WorkspaceResponse) -> bool,
    ) -> Result<WorkspaceResponse, String>
    + Send,
    progressive_refresh: impl FnMut(
        WorkspaceRequest,
        Arc<AtomicBool>,
        &mut dyn FnMut(WorkspaceResponse) -> bool,
    ) -> Result<WorkspaceResponse, String>
    + Send,
    stop: Arc<AtomicBool>,
    roster_changed: Option<Arc<RosterWakeSignal>>,
    source: WorkspaceSource,
    controls: WorkspaceControls<'_>,
) -> io::Result<WorkspaceExit> {
    run_workspace_internal(
        load,
        Some((Box::new(read), Box::new(progressive_refresh))),
        stop,
        roster_changed,
        source,
        controls,
    )
}

fn run_workspace_internal(
    mut load: impl FnMut(WorkspaceRequest) -> Result<WorkspaceResponse, String> + Send,
    readers: Option<(ReadLoader<'_>, RefreshLoader<'_>)>,
    stop: Arc<AtomicBool>,
    roster_changed: Option<Arc<RosterWakeSignal>>,
    source: WorkspaceSource,
    controls: WorkspaceControls<'_>,
) -> io::Result<WorkspaceExit> {
    let decision_home_enabled = decision_home_enabled(controls.decision_home);
    // Timing is opt-in and never writes over the terminal's alternate screen.
    let timings = std::env::var_os("AGENTURM_TIMINGS").is_some()
        && !std::io::IsTerminal::is_terminal(&std::io::stderr());
    let review_preferences = review_visibility::path();
    let include_reviews = review_preferences
        .as_deref()
        .is_some_and(review_visibility::read);
    let signals = terminal_signal::TerminalSignals::install()?;
    let result = std::thread::scope(|scope| -> io::Result<WorkspaceExit> {
        let (request, requests) = mpsc::channel();
        let (send, results) = mpsc::channel();
        let loader_stop = Arc::clone(&stop);
        scope.spawn(move || {
            load_workspace_requests(requests, send, &loader_stop, |request| match request {
                WorkspaceRequest::ReviewVisibility(include) => {
                    review_visibility::update(review_preferences.as_deref(), include)
                        .map(|()| WorkspaceResponse::ReviewVisibility(include))
                }
                request => load(request),
            });
        });
        let readers = readers.map(|(read, refresh)| WorkspaceReaders {
            foreground: reader::Reader::spawn_progressive(scope, read),
            refresh: reader::Reader::spawn_progressive(scope, refresh),
        });
        let backfill = controls.backfill.map(|read| {
            let display = Arc::new(BackfillDisplay::default());
            let worker = Arc::clone(&display);
            let stop = Arc::clone(&stop);
            scope.spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    let progress = read(worker.cancel.swap(false, Ordering::AcqRel));
                    if let Ok(mut current) = worker.progress.lock() {
                        *current = progress;
                    }
                    std::thread::park_timeout(Duration::from_millis(250));
                }
            });
            display
        });
        let stop_on_exit = StopWorkspaceLoader(&stop);
        let terminal_result = terminal::run_cockpit_terminal(|terminal| {
            let _mouse = navigation::MouseCapture::start()?;
            let mut workspace = Workspace::new();
            workspace.source = source;
            workspace.candidate_home = decision_home_enabled;
            workspace.readers = readers;
            workspace.include_reviews = include_reviews;
            // The documented opt-in must open the review inbox directly. A
            // hidden palette step was a usability dead end, not a feature.
            if evidence_inbox_opt_in() {
                workspace.home.active = true;
                workspace.request(
                    &request,
                    WorkspaceRequest::EvidenceInbox,
                    Change::EvidenceInbox,
                );
                if workspace.pending.is_some() {
                    workspace.message = Some("Loading review inbox…".into());
                }
            } else if workspace.candidate_home {
                workspace.home.active = true;
                workspace.request(
                    &request,
                    WorkspaceRequest::DecisionHome {
                        saved: source == WorkspaceSource::Archive,
                        selected: None,
                        filter: evidence_inbox::InboxFilter::All,
                    },
                    Change::DecisionHome,
                );
                if workspace.pending.is_some() {
                    workspace.message = Some("Loading decision home…".into());
                }
            }
            workspace.view_io.clipboard_cancel = Arc::clone(&stop);
            workspace.tracing_available = controls.tracing.is_some();
            workspace.first_visit =
                crate::first_visit::FirstVisit::new(workspace.tracing_available);
            let mut tracing = controls
                .tracing
                .map(|s| crate::tracing_setup::Picker::start(scope, s));
            let mut appearance = theme::Picker::new();
            let mut dirty = true;
            let idle_poll = Duration::from_millis(80);
            let mut result_poll = idle_poll;
            let mut prompt_shell_frame: Option<Instant> = None;
            let mut prompt_loading_since: Option<Instant> = None;
            loop {
                if let Some(signal) = signals.take() {
                    stop.store(true, Ordering::Release);
                    workspace.roster_refresh = None;
                    workspace.cancel_foreground_read();
                    workspace.dismiss_prompt();
                    workspace.redact_prompt_nav(true);
                    workspace.acknowledge_redaction();
                    break Ok(WorkspaceExit::Signal(signal));
                }
                let mut roster_wake_render_at = None;
                if let Some(display) = &backfill {
                    if std::mem::take(&mut workspace.cancel_backfill) {
                        display.cancel.store(true, Ordering::Release);
                    }
                    let progress = display.progress.try_lock().ok().map(|value| *value);
                    if let Some(progress) =
                        progress.filter(|progress| Some(*progress) != workspace.backfill)
                    {
                        workspace.backfill = Some(progress);
                        dirty = true;
                    }
                }
                workspace.pointer.backfilling = workspace
                    .backfill
                    .is_some_and(|job| job.state == BackfillState::Running);
                dirty |= workspace.poll_clipboard_copy();
                let first_visit_facts = workspace.first_visit_facts();
                workspace.first_visit.observe(first_visit_facts, None);

                if let Some(t) = tracing.as_mut() {
                    if std::mem::take(&mut workspace.tracing_request) {
                        t.open();
                    }
                    dirty |= t.poll();
                }
                dirty |= workspace.poll_prompt_delivery();
                dirty |= workspace.poll_readers(&mut roster_wake_render_at);
                let prompt_body_held = prompt_body_wait(
                    prompt_shell_frame,
                    Instant::now(),
                    workspace
                        .prompt_nav
                        .as_ref()
                        .is_some_and(|nav| nav.read_pending() && !nav.reader_open()),
                )
                .is_some();
                if !prompt_body_held && let Ok(result) = results.try_recv() {
                    let conversation_result = matches!(
                        &result,
                        Ok(WorkspaceResponse::Work(WorkResult::Conversation(_)))
                    );
                    if conversation_result
                        || (workspace.pending.is_none() && workspace.superseded_pending.is_empty())
                    {
                        dirty |= workspace.finish_conversation_result(result);
                    } else {
                        if matches!(workspace.pending, Some(Change::RefreshSessions)) {
                            let wake = workspace.roster_wake_at.take();
                            if matches!(&result, Ok(WorkspaceResponse::Sessions(_))) {
                                roster_wake_render_at = wake;
                            }
                        }
                        workspace.finish(result);
                        if let Some((next, change)) = workspace.deferred_request.take() {
                            workspace.request(&request, next, change);
                        }
                        if workspace.work.is_some()
                            && let Some(queued) = workspace.queued_prompt.take()
                        {
                            workspace.reveal(&request, queued);
                        }
                        dirty = true;
                    }
                }
                dirty |= workspace.maybe_request_conversation(&request);
                workspace.start_deferred_prompt_read(&request);
                if workspace.pending.is_none()
                    && !workspace.agents.paused
                    && Instant::now() >= workspace.refresh_after
                    && let Some(refresh) = workspace
                        .work
                        .as_ref()
                        .and_then(Workbench::workflow_refresh)
                {
                    workspace.refresh_after = Instant::now() + REFRESH_INTERVAL;
                    workspace.request(
                        &request,
                        WorkspaceRequest::Work(refresh),
                        Change::Work(None),
                    );
                    dirty = true;
                }
                let decision_surface = workspace.decision_home_refresh_mode().is_some();
                if decision_surface {
                    let wake_at = roster_changed.as_deref().and_then(RosterWakeSignal::take);
                    if wake_at.is_some() {
                        workspace.refresh_coordinator.note_history_change();
                    }
                    dirty |= workspace.refresh_visible_if_due(&request, wake_at, timings);
                } else {
                    dirty |=
                        workspace.refresh_permissions_if_due(&request, roster_changed.as_deref());
                    dirty |= workspace.refresh_request_if_due(&request, roster_changed.as_deref());
                    dirty |= workspace.refresh_roster_if_due(
                        &request,
                        roster_changed.as_deref(),
                        timings,
                    );
                }
                dirty |= workspace.expire_prompt(Instant::now());
                let tracing_visible = workspace.prompt.is_none()
                    && !workspace
                        .prompt_nav
                        .as_ref()
                        .is_some_and(|nav| nav.reader_open() || nav.read_pending())
                    && !appearance.active();
                let loading_initial = workspace
                    .prompt_nav
                    .as_ref()
                    .is_some_and(prompt::PromptNavigator::loading_initial_page);
                if loading_initial {
                    prompt_loading_since.get_or_insert_with(Instant::now);
                } else {
                    prompt_loading_since = None;
                }
                let defer_loading_render = loading_initial
                    && prompt_loading_since
                        .is_some_and(|started| started.elapsed() < PROMPT_LOADING_RENDER_DELAY);
                if dirty && !defer_loading_render {
                    result_poll = Duration::from_millis(2);
                    let active = workspace.private_display_gate();
                    let gate = active.as_ref().and_then(|active| active.lock().ok());
                    if active.is_some() {
                        workspace.enforce_private_display_gate(
                            gate.as_deref().copied().unwrap_or(false),
                        );
                    }
                    terminal.draw(|frame| {
                        draw_workspace(frame, &mut workspace);
                        if workspace.prompt.is_none()
                            && !workspace
                                .prompt_nav
                                .as_ref()
                                .is_some_and(|nav| nav.reader_open())
                        {
                            appearance.draw(frame);
                            if tracing_visible && let Some(t) = tracing.as_mut() {
                                t.draw(frame);
                            }
                        }
                    })?;
                    if let Some(raised_at) = roster_wake_render_at.take() {
                        eprintln!(
                            "agenturm timing: roster_wake_to_render_ms={}",
                            raised_at.elapsed().as_millis()
                        );
                    }
                    workspace.acknowledge_redaction();
                    drop(gate);
                    let decision_home_useful =
                        !workspace.candidate_home || workspace.decision_home.is_some();
                    if workspace.prompt.is_none()
                        && workspace.inbox_state.is_none()
                        && decision_home_useful
                        && !appearance.active()
                    {
                        workspace.first_visit.note_value_presented();
                        if workspace.first_visit.take_offer()
                            && let Some(t) = tracing.as_mut()
                        {
                            t.offer();
                        }
                    }
                    if workspace
                        .prompt_nav
                        .as_ref()
                        .is_some_and(|nav| nav.read_pending() && !nav.reader_open())
                    {
                        prompt_shell_frame = Some(Instant::now());
                    } else if !workspace
                        .prompt_nav
                        .as_ref()
                        .is_some_and(|nav| nav.read_pending())
                    {
                        prompt_shell_frame = None;
                    }
                    dirty = false;
                }
                // Async work can queue a public resume command without a
                // further key event. Flush only after public redraw/ACK and
                // never overlap a native pasteboard writer with another copy.
                if workspace.prompt.is_none()
                    && !workspace
                        .prompt_nav
                        .as_ref()
                        .is_some_and(|nav| nav.reader_open())
                    && workspace.prompt_receiver.is_none()
                    && workspace.redact_then_acknowledge.is_none()
                    && workspace.view_io.native_copy.is_none()
                    && let Some(pending) = workspace.view_io.clipboard.take()
                {
                    let view_io::PendingClipboard { delivery, subject } = pending;
                    match delivery {
                        crate::loaded_view::ClipboardDelivery::Terminal { request } => {
                            use std::io::Write;
                            let mut output = io::stdout().lock();
                            output.write_all(&request)?;
                            output.flush()?;
                        }
                        crate::loaded_view::ClipboardDelivery::Native { payload } => {
                            workspace.start_native_clipboard(payload, subject);
                        }
                    }
                    if workspace.view_io.clipboard.is_none() {
                        workspace.view_io.clipboard =
                            workspace.view_io.queued_clipboard.pop_front();
                    }
                }
                // A completed loader request cannot wake crossterm. Keep the
                // prompt open/reveal lane on a short bounded poll instead of
                // the idle backoff so page and reveal results surface promptly
                // even when the host timer is coarse.
                let prompt_waiting = workspace.prompt_nav.is_some()
                    && (workspace.pending.is_some()
                        || workspace.prompt_receiver.is_some()
                        || workspace
                            .prompt_nav
                            .as_ref()
                            .is_some_and(|nav| nav.read_pending()));
                let waiting = workspace.pending.is_some()
                    || workspace.prompt_receiver.is_some()
                    || workspace.roster_refresh.is_some()
                    || workspace.view_io.clipboard.is_some()
                    || workspace.view_io.native_copy.is_some();
                let awaiting_body = workspace
                    .prompt_nav
                    .as_ref()
                    .is_some_and(|nav| nav.read_pending() && !nav.reader_open());
                // The first decision Home projection is a bounded local read
                // whose summary must surface before the full follow-up can
                // occupy the UI poll interval. Keep that initial wait short;
                // once the full page has loaded, normal idle backoff resumes.
                let first_decision_home = !workspace.decision_full_loaded
                    && matches!(workspace.pending, Some(Change::DecisionHome));
                if first_decision_home {
                    result_poll = Duration::from_millis(1);
                }
                let wait = prompt_body_wait(prompt_shell_frame, Instant::now(), awaiting_body)
                    .unwrap_or_else(|| {
                        next_poll_wait(prompt_waiting, waiting, result_poll, idle_poll)
                    });
                result_poll = (result_poll * 2).min(idle_poll);
                if event::poll(wait)? {
                    match event::read()? {
                        Event::Key(key)
                            if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) =>
                        {
                            if tracing_visible
                                && let Some(t) = tracing.as_mut()
                                && t.handles_key(key)
                            {
                                t.key(key);
                                dirty = true;
                                continue;
                            }
                            if workspace.prompt.is_none()
                                && !workspace
                                    .prompt_nav
                                    .as_ref()
                                    .is_some_and(|nav| nav.reader_open() || nav.read_pending())
                                && appearance.key(key)
                            {
                                dirty = true;
                                continue;
                            }
                            workspace.pointer.reset_click();
                            let quit = workspace.key(&request, key);
                            if std::mem::take(&mut workspace.theme_request) {
                                appearance.open();
                            }
                            if quit {
                                stop.store(true, Ordering::Release);
                                workspace.roster_refresh = None;
                                workspace.cancel_foreground_read();
                                // Keep the proof fence until a flushed non-private
                                // frame replaces the modal, including q and Ctrl-C.
                                let redacted = workspace.dismiss_prompt();
                                let inline_redacted = workspace.redact_prompt_nav(true);
                                if redacted
                                    || inline_redacted
                                    || workspace.redact_then_acknowledge.is_some()
                                {
                                    terminal.draw(|frame| {
                                        draw_workspace(frame, &mut workspace);
                                        if workspace.prompt.is_none() {
                                            appearance.draw(frame);
                                        }
                                    })?;
                                    workspace.acknowledge_redaction();
                                }
                                break Ok(WorkspaceExit::Closed);
                            }
                            dirty = true;
                        }
                        Event::Mouse(event) if !appearance.active() => {
                            if tracing_visible
                                && let Some(t) = tracing.as_mut()
                                && t.active()
                            {
                                t.mouse(event);
                                dirty = true;
                                continue;
                            }
                            dirty |= workspace.mouse(&request, event);
                            if std::mem::take(&mut workspace.theme_request) {
                                appearance.open();
                            }
                        }
                        Event::Resize(_, _) => {
                            workspace.pointer.reset_click();
                            dirty = true;
                        }
                        _ => {}
                    }
                }
            }
        });
        drop(stop_on_exit);
        drop(request);
        terminal_result
    });
    match result {
        Ok(exit) => Ok(signals.take().map_or(exit, WorkspaceExit::Signal)),
        Err(error) => Err(error),
    }
}

fn pending_evidence_titles(selection: &HistorySelection) -> Option<(&'static str, &'static str)> {
    match selection {
        HistorySelection::ReviewEdits(_) => Some(("Review file edits", "Retained edit evidence")),
        HistorySelection::Session(_, SessionView::Overview) => {
            Some(("Session inspector", "Session overview"))
        }
        HistorySelection::Session(_, SessionView::Details) => {
            Some(("Session inspector", "Session details"))
        }
        HistorySelection::Session(_, SessionView::Changes) => {
            Some(("Session inspector", "Changes"))
        }
        HistorySelection::Session(_, SessionView::Permissions) => {
            Some(("Session inspector", "Permissions"))
        }
        HistorySelection::All(WorkspaceView::Activity)
        | HistorySelection::Session(_, SessionView::Activity) => Some(("Work log", "Event detail")),
        HistorySelection::All(WorkspaceView::Mcp) => Some(("MCP", "Tool call")),
        HistorySelection::All(WorkspaceView::Findings) => Some(("Findings", "Evidence inspector")),
        HistorySelection::All(WorkspaceView::Host) => Some(("Host now", "Collection status")),
        HistorySelection::All(WorkspaceView::Usage)
        | HistorySelection::Session(_, SessionView::Usage) => Some(("Usage", "Metric inspector")),
        HistorySelection::Session(_, SessionView::Metrics) => {
            Some(("Metrics", "All authorized OTLP sources"))
        }
        HistorySelection::All(WorkspaceView::Traces)
        | HistorySelection::Session(_, SessionView::Traces)
        | HistorySelection::McpTraces { .. } => Some(("Traces", "Execution tree")),
        _ => None,
    }
}

struct ReviewEditView<'a> {
    owner_label: &'a str,
    entries: &'a [OperationDetailEntry],
    older: bool,
    newer: bool,
    preview: bool,
    pending: bool,
    message: Option<&'a str>,
}

fn draw_review_edits(frame: &mut Frame, view: ReviewEditView<'_>, selection: &mut ListState) {
    let [context, list, receipt, footer] = Layout::vertical([
        Constraint::Length(4),
        Constraint::Min(3),
        Constraint::Length(3),
        Constraint::Length(3),
    ])
    .areas(frame.area());
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(" Review file edits").style(heading_style()),
            Line::from(format!(" {}", visible_text(view.owner_label))),
        ]),
        context,
    );
    if view.entries.is_empty() {
        frame.render_widget(
            Paragraph::new(if view.older {
                "No eligible edits in this range. ] to look further back."
            } else {
                "No eligible edits in this retained range."
            })
            .wrap(Wrap { trim: true })
            .block(panel(" Codex file edits ")),
            list,
        );
    } else {
        frame.render_stateful_widget(
            List::new(
                view.entries
                    .iter()
                    .map(|entry| ListItem::new(visible_text(&entry.label))),
            )
            .block(panel(" Recorded file edits "))
            .highlight_symbol("› ")
            .highlight_style(selection_style()),
            list,
            selection,
        );
    }
    if let Some(entry) = selection
        .selected()
        .and_then(|index| view.entries.get(index))
    {
        frame.render_widget(
            Paragraph::new(format!(" Selected edit · {}", visible_text(&entry.label)))
                .wrap(Wrap { trim: true }),
            receipt,
        );
    }
    let mut navigation = String::from("↑↓ select · Esc Review");
    if view.preview && !view.entries.is_empty() {
        navigation.push_str(" · Enter reveal");
    }
    let mut paging = String::new();
    if view.older {
        paging.push_str("] older · ");
    }
    if view.newer {
        paging.push_str("[ newer · ");
    }
    paging.push_str("l latest at this snapshot");
    let status = if view.pending {
        "Reading selected evidence…"
    } else if !view.preview {
        "Recorded metadata · private preview unavailable"
    } else if view.older {
        "More retained history available"
    } else {
        "Reached the beginning of retained history"
    };
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(visible_text(view.message.unwrap_or(status))),
            Line::from(navigation).style(label_style()),
            Line::from(paging).style(label_style()),
        ]),
        footer,
    );
}

// The chooser still matches against its original query/key. Only the search
// field changes when showing that query would disclose a private reference.
fn private_session_query(workspace: &Workspace) -> bool {
    if workspace.palette.kind() != Some(palette::Kind::Sessions) {
        return false;
    }
    let query = workspace.palette.query().trim();
    !query.is_empty()
        && (has_opaque_reference(query)
            || workspace.agents.catalog.as_ref().is_some_and(|catalog| {
                query.split_whitespace().any(|word| {
                    catalog.sessions.iter().any(|row| {
                        word.eq_ignore_ascii_case(&row.session_id)
                            || word.eq_ignore_ascii_case(&row.harness_id)
                            || row
                                .worker_id
                                .as_ref()
                                .is_some_and(|id| word.eq_ignore_ascii_case(id))
                    })
                })
            }))
}

fn draw_workspace(frame: &mut Frame, workspace: &mut Workspace) {
    workspace.pointer.clear_frame();
    if let Some(nav) = &mut workspace.prompt_nav {
        nav.clear_pointer();
    }
    draw_workspace_base(frame, workspace);
    if workspace.palette.is_open() || workspace.inspect_picker.is_open() {
        // Modals own their own hints; never leave the global footer key strip
        // dimmed behind them.
        let area = frame.area();
        if area.height > 0 {
            let footer = Rect::new(area.x, area.bottom() - 1, area.width, 1);
            frame.render_widget(ratatui::widgets::Clear, footer);
        }
    }
    if workspace.inspect_picker.is_open() {
        workspace.pointer.clear_frame();
        workspace.inspect_picker.draw(frame, &mut workspace.pointer);
    }
    if workspace.assistant_access.is_open() {
        workspace.assistant_access.draw(frame);
    }
    if workspace.candidate_home {
        workspace.privacy.draw(frame);
    }
    if workspace.help.is_open() || workspace.palette.is_open() {
        workspace.pointer.clear_frame();
    }
    if workspace.help.is_open() {
        workspace.help.draw(frame);
    } else if workspace.palette.is_open() {
        workspace
            .palette
            .draw_with_query_visibility(frame, private_session_query(workspace));
    }
}

fn draw_backfill(frame: &mut Frame, area: Rect, progress: BackfillProgress) {
    let state = match progress.state {
        BackfillState::Idle => "Idle",
        BackfillState::Running => "Running",
        BackfillState::Paused => "Paused",
        BackfillState::Failed => "Failed",
        BackfillState::Cancelling => "Cancelling",
        BackfillState::Cancelled => "Cancelled",
        BackfillState::Completed => "Completed",
    };
    let phase = match progress.phase {
        Some(BackfillPhase::Sessions) => " · Sessions",
        Some(BackfillPhase::Messages) => " · Messages",
        Some(BackfillPhase::Parts) => " · Parts",
        Some(BackfillPhase::Transcript) => " · Transcript",
        None => "",
    };
    let action = if progress.state == BackfillState::Running {
        " · C Cancel backfill"
    } else {
        ""
    };
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(format!("Backfilling recent sessions · {state}{phase}")),
            Line::from("Latest 10 sessions per runtime updated within 48 hours"),
            Line::from(format!("Existing history is retained{action}")),
        ])
        .style(surface(theme::palette().surface)),
        area,
    );
}

fn conversation_page_requires_reload(page: &ConversationPage) -> bool {
    let recoverable = |reason: &str| {
        reason == CONVERSATION_REFRESH_REQUIRED || reason == LEGACY_CONVERSATION_SNAPSHOT_STALE
    };
    if page.notice.as_deref().is_some_and(recoverable) {
        return true;
    }
    [
        page.request.as_ref(),
        page.latest_instruction.as_ref(),
        page.pending_question.as_ref(),
        page.reply.as_ref(),
    ]
    .into_iter()
    .flatten()
    .any(|part| {
        matches!(
            &part.state,
            ConversationPartState::Stale(reason) if recoverable(reason)
        )
    })
}

fn page_reply_available(page: &ConversationPage) -> bool {
    page.reply.as_ref().is_some_and(|reply| {
        reply.state == ConversationPartState::Available && reply.excerpt.is_some()
    }) && page.reply_entry.is_some()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PendingReplyDisplay {
    Waiting,
    NoReplyCaptured,
}

/// Require active evidence before calling an unanswered request "Waiting".
/// A completed run (or a merely running control without an active operation
/// after the request) is reported as "No reply captured", never as waiting.
fn pending_reply_display(view: &HistoryView, page: &ConversationPage) -> PendingReplyDisplay {
    let Some(pending) = page.pending_question.as_ref() else {
        return PendingReplyDisplay::NoReplyCaptured;
    };
    let active_state = match &view.selection {
        HistorySelection::Session(session, _) => matches!(
            session.state.as_deref(),
            Some("running" | "working" | "active" | "in_progress")
        ),
        _ => false,
    };
    let mut latest_lifecycle: Option<&str> = None;
    let mut active_tool = false;
    let mut timeline: Vec<(u64, Option<&str>)> = Vec::new();
    for (at, state) in &view.lifecycle_events {
        if *at >= pending.timestamp {
            timeline.push((*at, Some(state.as_str())));
        }
    }
    for at in &view.tool_started_at {
        if *at >= pending.timestamp {
            timeline.push((*at, None));
        }
    }
    timeline.sort_by_key(|(at, _)| *at);
    for (_, event) in timeline {
        match event {
            Some(state) => {
                latest_lifecycle = Some(state);
                if matches!(state, "running" | "working" | "active" | "in_progress") {
                    active_tool = false;
                }
            }
            None => active_tool = true,
        }
    }
    if let Some(state) = latest_lifecycle {
        return if matches!(state, "running" | "working" | "active" | "in_progress") {
            PendingReplyDisplay::Waiting
        } else {
            PendingReplyDisplay::NoReplyCaptured
        };
    }
    if active_tool && active_state {
        PendingReplyDisplay::Waiting
    } else {
        PendingReplyDisplay::NoReplyCaptured
    }
}

fn clean_conversation_excerpt(text: &str, limit: usize) -> Option<String> {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.is_empty() {
        return None;
    }
    if joined.chars().count() <= limit {
        return Some(joined);
    }
    let mut bounded: String = joined.chars().take(limit.saturating_sub(1)).collect();
    bounded.push('…');
    Some(bounded)
}

fn clean_conversation_status(reason: &str) -> String {
    let joined = reason.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.is_empty() {
        return "unavailable".into();
    }
    if joined.chars().count() <= 140 {
        joined
    } else {
        joined.chars().take(139).collect::<String>() + "…"
    }
}

fn conversation_part_row(part: &ConversationPart, label: &str, limit: usize) -> Option<MetricRow> {
    let value = match &part.state {
        ConversationPartState::Available => match part
            .excerpt
            .as_deref()
            .and_then(|text| clean_conversation_excerpt(text, limit))
        {
            Some(value) => value,
            None => "Unavailable · no verified excerpt".into(),
        },
        ConversationPartState::PermissionRequired(reason) => {
            format!(
                "Permission required · {}",
                clean_conversation_status(reason)
            )
        }
        ConversationPartState::Denied(reason) => {
            format!("Denied · {}", clean_conversation_status(reason))
        }
        ConversationPartState::Unavailable(reason) => {
            format!("Unavailable · {}", clean_conversation_status(reason))
        }
        ConversationPartState::Stale(reason) => {
            format!("Stale · {}", clean_conversation_status(reason))
        }
    };
    Some(MetricRow {
        label: label.into(),
        value,
    })
}

fn same_conversation_part(left: &ConversationPart, right: &ConversationPart) -> bool {
    left.event_id == right.event_id
        && left.revision == right.revision
        && left.turn_id == right.turn_id
}

fn access_row(access: &ConversationAccess) -> MetricRow {
    MetricRow {
        label: "Reply access".into(),
        value: assistant_access::concise_access_summary(access).into(),
    }
}

fn first_use_reply_action(access: Option<&ConversationAccess>) -> bool {
    access.is_some_and(|access| !access.granted && access.can_grant)
}

/// Compose the compact Overview's transient conversation rows above observed
/// work. The agent reply is attributed and the largest section; pending
/// questions never display a previous reply; permission, denial and limit
/// states carry no private body and are never silently hidden.
fn compose_conversation_rows(
    page: &ConversationPage,
    pending_display: PendingReplyDisplay,
) -> (Vec<MetricRow>, bool) {
    let mut rows = Vec::new();
    if let Some(request) = &page.request
        && let Some(row) = conversation_part_row(request, "You asked", 180)
    {
        rows.push(row);
    }
    if let Some(pending) = &page.pending_question {
        let shown_as_request = page
            .request
            .as_ref()
            .is_some_and(|request| same_conversation_part(request, pending));
        let shown_as_instruction = page
            .latest_instruction
            .as_ref()
            .is_some_and(|instruction| same_conversation_part(instruction, pending));
        if !shown_as_request
            && !shown_as_instruction
            && let Some(row) = conversation_part_row(pending, "Latest request", 180)
        {
            rows.push(row);
        }
    }
    if let Some(instruction) = &page.latest_instruction
        && page
            .request
            .as_ref()
            .is_none_or(|request| !same_conversation_part(request, instruction))
        && let Some(row) = conversation_part_row(instruction, "Latest instruction", 180)
    {
        rows.push(row);
    }
    if page.pending_question.is_some() {
        rows.push(MetricRow {
            label: "Agent reply".into(),
            value: match pending_display {
                PendingReplyDisplay::Waiting => {
                    "Waiting for a reply · this question is not paired with an earlier answer"
                        .into()
                }
                PendingReplyDisplay::NoReplyCaptured => "No reply captured for this turn".into(),
            },
        });
        if let Some(access) = &page.access {
            rows.push(access_row(access));
        }
        return (rows, false);
    }
    let first_use = first_use_reply_action(page.access.as_ref());
    let mut reply_available = false;
    if let Some(reply) = &page.reply {
        let first_use_permission_notice =
            first_use && matches!(reply.state, ConversationPartState::PermissionRequired(_));
        if !first_use_permission_notice {
            let complete = reply.finality == Some(ReplyFinality::Complete);
            let label = if reply.kind == ConversationPartKind::Reply {
                if complete {
                    "Agent reported"
                } else {
                    "Latest reply"
                }
            } else {
                "Agent reply"
            };
            if let Some(row) = conversation_part_row(reply, label, 520) {
                if reply.state == ConversationPartState::Available && reply.excerpt.is_some() {
                    reply_available = page.reply_entry.is_some();
                }
                rows.push(row);
            }
        }
    } else if !first_use {
        let value = match &page.access {
            Some(access) if !access.granted && !access.can_grant => {
                "Unavailable · assistant reply capability is not supported for this source".into()
            }
            _ => "No reply captured for this turn".into(),
        };
        rows.push(MetricRow {
            label: "Agent reply".into(),
            value,
        });
    }
    if let Some(access) = &page.access {
        rows.push(access_row(access));
    }
    if let Some(notice) = &page.notice
        && !notice.trim().is_empty()
    {
        rows.push(MetricRow {
            label: "Conversation".into(),
            value: clean_conversation_status(notice),
        });
    }
    (rows, reply_available)
}

fn merge_status_line(base: &str, overlay: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in base.split(" · ").chain(overlay.split(" · ")) {
        let part = part.trim();
        if !part.is_empty() && !parts.contains(&part) {
            parts.push(part);
        }
    }
    parts.join(" · ")
}

fn compose_home_status_line(overlay: &str, base: &str, width: u16) -> String {
    let fits =
        |text: &str| ratatui::text::Span::raw(format!(" {text}")).width() <= usize::from(width);
    let mut base_parts: Vec<&str> = base
        .split(" · ")
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    let all = merge_status_line(overlay, &base_parts.join(" · "));
    if fits(&all) {
        return all;
    }
    // At narrow widths keep the material uncertainty (Partial history) ahead
    // of counts, and do not repeat refresh instructions already in the overlay.
    if let Some(position) = base_parts
        .iter()
        .position(|part| *part == "Partial history")
    {
        let partial = base_parts.remove(position);
        base_parts.insert(0, partial);
    }
    base_parts.retain(|part| {
        !(overlay.contains("Refresh") && part.starts_with("R refresh"))
            && !(part.starts_with("All ") && part.contains(" runs"))
            && !part.starts_with("Capture ")
            && !part.starts_with("Working ·")
            && !part.starts_with("Review ·")
            && !part.starts_with("Needs you ·")
    });
    while !base_parts.is_empty() {
        let candidate = merge_status_line(overlay, &base_parts.join(" · "));
        if fits(&candidate) {
            return candidate;
        }
        base_parts.pop();
    }
    merge_status_line(overlay, "")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CollectionNoticeState {
    Denied,
    Disabled,
    Disconnected,
    Partial,
    Stale,
    SavedHistory,
    Unavailable,
}

impl CollectionNoticeState {
    fn label(self) -> &'static str {
        match self {
            Self::Denied => "Permission denied",
            Self::Disabled => "Collection disabled",
            Self::Disconnected => "Disconnected",
            Self::Partial => "Partial coverage",
            Self::Stale => "Stale",
            Self::SavedHistory => "Saved history",
            Self::Unavailable => "Unavailable",
        }
    }

    fn consequence(self) -> &'static str {
        match self {
            Self::Denied => "permission denied; saved history stays readable",
            Self::Disabled => "live collection is off for this scope",
            Self::Disconnected => "source is not reachable; saved history stays readable",
            Self::Partial => "only part of the page is covered",
            Self::Stale => "shown state may lag live sources",
            Self::SavedHistory => "showing saved history; live sources are not current",
            Self::Unavailable => "collection status is unavailable; saved history stays readable",
        }
    }

    fn next_step(self) -> &'static str {
        match self {
            Self::Denied => "review source permissions, then retry",
            Self::Disabled => "use saved history or enable the source",
            Self::Disconnected => "check the source connection, then retry",
            Self::Partial => "narrow the request or refresh",
            Self::Stale => "refresh the view",
            Self::SavedHistory => "refresh or open collection diagnostics",
            Self::Unavailable => "reopen diagnostics after checking the source",
        }
    }
}

struct ClassifiedCollectionNotice {
    source: String,
    summary: String,
    diagnostic: String,
}

fn sanitize_collection_diagnostic(raw: &str) -> String {
    let mut words = Vec::new();
    for word in raw.split_whitespace() {
        let trimmed = word.trim_matches(|character: char| {
            matches!(character, '"' | '\'' | '(' | ')' | ',' | ';')
        });
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("ws://")
            || lower.starts_with("wss://")
        {
            words.push("<url>");
        } else if lower.starts_with("bearer")
            || (trimmed.contains('=')
                && [
                    "token",
                    "key",
                    "secret",
                    "password",
                    "authorization",
                    "auth",
                ]
                .iter()
                .any(|needle| lower.contains(needle)))
        {
            words.push("<redacted>");
        } else if trimmed.starts_with('/') || trimmed.starts_with("~/") || trimmed.starts_with("./")
        {
            words.push("<path>");
        } else {
            words.push(trimmed);
        }
    }
    let mut clean: String = words
        .join(" ")
        .chars()
        .filter(|character| !character.is_control())
        .collect();
    if clean.chars().count() > 160 {
        clean = clean.chars().take(159).collect::<String>() + "…";
    }
    clean
}

fn classify_collection_notice(raw: &str) -> ClassifiedCollectionNotice {
    let lower = raw.to_ascii_lowercase();
    let state = if lower.contains("permission denied") || lower.contains("denied") {
        CollectionNoticeState::Denied
    } else if lower.contains("disabled")
        || lower.contains("explicit database")
        || lower.contains("live collection is off")
    {
        CollectionNoticeState::Disabled
    } else if lower.contains("partial")
        || lower.contains("incomplete")
        || lower.contains("coverage")
        || lower.contains("limit")
        || lower.contains("omitted")
        || lower.contains("outside")
    {
        CollectionNoticeState::Partial
    } else if lower.contains("stale") || lower.contains("older than live") || lower.contains("lag")
    {
        CollectionNoticeState::Stale
    } else if lower.contains("unavailable")
        || lower.contains("disconnected")
        || lower.contains("failed")
        || lower.contains("failure")
        || lower.contains("error")
    {
        CollectionNoticeState::Disconnected
    } else if lower.contains("showing saved history") || lower.contains("saved history") {
        CollectionNoticeState::SavedHistory
    } else {
        CollectionNoticeState::Unavailable
    };
    let first_word = raw
        .split_whitespace()
        .next()
        .unwrap_or("Collection")
        .trim_matches(|character: char| {
            !character.is_ascii_alphanumeric()
                && character != '.'
                && character != '_'
                && character != '-'
        });
    let parsed = first_word.trim_end_matches(':');
    let source = if agenturm_kernel::ExtensionId::parse(parsed).is_ok()
        || matches!(parsed, "OTLP" | "Discovery" | "Collection" | "Embedded")
    {
        parsed.to_owned()
    } else {
        "Collection".to_owned()
    };
    let summary = format!(
        "{source} · {} · {} · Next: {}",
        state.label(),
        state.consequence(),
        state.next_step()
    );
    let detail_input = raw
        .trim()
        .strip_prefix(&source)
        .and_then(|rest| rest.strip_prefix(':'))
        .map(str::trim)
        .unwrap_or(raw);
    ClassifiedCollectionNotice {
        source,
        summary,
        diagnostic: sanitize_collection_diagnostic(detail_input),
    }
}

fn classified_notice_lines(notice: &str) -> (Vec<String>, Vec<String>) {
    let mut summaries = Vec::new();
    let mut details = Vec::new();
    for line in notice
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        let classified = classify_collection_notice(line);
        if !summaries.contains(&classified.summary) {
            summaries.push(classified.summary.clone());
        }
        if !classified.diagnostic.is_empty() && classified.diagnostic != classified.source {
            let detail = format!("{} · {}", classified.source, classified.diagnostic);
            if !details.contains(&detail) {
                details.push(detail);
            }
        }
    }
    (summaries, details)
}

fn draw_decision_home_overlays(frame: &mut Frame, workspace: &Workspace) {
    let area = frame.area();
    if area.width < 60 || area.height < 18 {
        return;
    }
    let mut parts: Vec<String> = Vec::new();
    if let Some(notice) = &workspace.decision_home_notice {
        parts.push(notice.clone());
    }
    let visits_summary = workspace.decision_visits.as_ref().and_then(|visits| {
        let summary = decision_visits::counts_summary(visits.counts);
        (!summary.is_empty()).then_some((summary, visits.counts.total()))
    });
    if let Some((summary, _)) = visits_summary.as_ref() {
        parts.push(format!("While away · {summary}"));
    }
    if workspace.first_visit.state().is_some() {
        if let Some(line) = workspace.first_visit.status_line() {
            parts.push(line);
        }
    } else if visits_summary.is_none()
        && let Some(visits) = &workspace.decision_visits
    {
        let _ = visits;
        parts.push("While away · No changes".to_owned());
    }
    if let Some(health) = &workspace.decision_health
        && parts.is_empty()
        && (health.model().has_attention() || health.model().coverage_limited())
    {
        parts.push(format!("Health · {}", health.model().strip_summary()));
    }
    if parts.is_empty() {
        return;
    }
    // Compose with the presenter's own message line instead of painting over
    // it: one non-overlapping status line on the very first frame.
    let base = workspace
        .decision_home
        .as_ref()
        .map(|presenter| presenter.message_line())
        .unwrap_or("");
    let combined = compose_home_status_line(&parts.join(" · "), base, area.width);
    let text = format!(" {combined}");
    let clipped = theme::clip_cells(&text, usize::from(area.width));
    let row = Rect::new(area.x, area.y + 1, area.width, 1);
    frame.render_widget(ratatui::widgets::Clear, row);
    frame.render_widget(Paragraph::new(clipped).style(theme::muted()), row);
}

fn draw_workspace_overview(frame: &mut Frame, area: Rect, workspace: &mut Workspace) {
    if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
        frame.render_widget(
            Paragraph::new("Terminal too small · widen the window to inspect Agenturm")
                .centered()
                .style(theme::foreground(theme::palette().primary)),
            area,
        );
        return;
    }
    let [head, body, foot] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .areas(area);
    frame.render_widget(
        Paragraph::new(Line::styled(" Workspace overview", heading_style())).block(
            Block::default()
                .borders(Borders::BOTTOM)
                .border_style(theme::foreground(theme::palette().border_subtle)),
        ),
        head,
    );
    let summary = workspace.overview_summary();
    let total: usize = summary.groups.iter().map(|group| group.entries.len()).sum();
    let selected = workspace.overview_cursor.min(total.saturating_sub(1));
    let width = usize::from(body.width.saturating_sub(2)).max(1);
    let mut lines: Vec<Line<'static>> = Vec::new();
    if summary.groups.is_empty() {
        lines.push(Line::styled(
            " Nothing needs action and no recent outcome is recorded on this loaded page",
            theme::muted(),
        ));
    } else {
        let mut index = 0usize;
        for group in &summary.groups {
            lines.push(Line::styled(
                format!(" {}", visible_text(&group.label)),
                heading_style(),
            ));
            for entry in &group.entries {
                let marker = if index == selected { "› " } else { "  " };
                let mut meta = format!(
                    "{} · {} · {}",
                    entry.kind.label(),
                    visible_text(&entry.run_label),
                    visible_text(&entry.runtime)
                );
                if !entry.detail.trim().is_empty() {
                    meta.push_str(" · ");
                    meta.push_str(&visible_text(entry.detail.trim()));
                }
                if let Some(at) = entry.when_unix_ns {
                    let age = age(at);
                    if age != "—" {
                        meta.push_str(" · ");
                        meta.push_str(&age);
                    }
                }
                let text = format!("{marker}{meta}");
                let line = if index == selected {
                    Line::styled(theme::clip_cells(&text, width), selection_style())
                } else {
                    Line::from(format!(" {}", theme::clip_cells(&text, width)))
                };
                lines.push(line);
                index += 1;
            }
        }
    }
    let height = usize::from(body.height);
    let offset = selected.saturating_sub(height.saturating_sub(2));
    frame.render_widget(
        Paragraph::new(lines.into_iter().skip(offset).collect::<Vec<_>>()),
        body,
    );
    let footer = workspace.message.as_deref().map_or_else(
        || "↑↓ select · Enter open run · Esc back".to_owned(),
        str::to_owned,
    );
    frame.render_widget(
        Paragraph::new(crate::components::legend(&footer, foot)),
        foot,
    );
}

fn draw_workspace_base(frame: &mut Frame, workspace: &mut Workspace) {
    let full = frame.area();
    let inspector_archive = workspace.source == WorkspaceSource::Archive;
    let inspector_collision = workspace.inspector_header_collision();
    frame.render_widget(
        Block::default().style(surface(theme::palette().canvas)),
        full,
    );
    if let Some(prompt) = &mut workspace.prompt {
        prompt.draw(frame);
        return;
    }
    if let Some(form) = &workspace.view_io.review_form {
        view_io::draw_review_export(frame, form, workspace.message.as_deref());
        return;
    }
    if let Some(form) = &workspace.view_io.form {
        view_io::draw(frame, form, workspace.message.as_deref());
        return;
    }
    if let Some(investigation) = &mut workspace.investigation {
        investigation.draw(
            frame,
            workspace.pending.is_some(),
            workspace.message.as_deref(),
            &workspace.agents.catalog_labels,
        );
        return;
    }
    if permissions::draw(frame, workspace) {
        return;
    }
    if let Some(request) = workspace
        .request_detail
        .as_ref()
        .filter(|detail| detail.depth == workspace.history.len())
        .map(|detail| &detail.request)
    {
        let parent = workspace.request_parent(request).is_some();
        let owner = workspace.agents.catalog.as_ref().and_then(|catalog| {
            catalog.sessions.iter().find(|row| {
                row.harness_id == request.owner.source
                    && row.session_id == request.owner.session
                    && row.worker_id == request.owner.worker
            })
        });
        draw_home_request(
            frame,
            workspace.request_detail.as_mut().unwrap(),
            RequestPresentation {
                labels: &workspace.agents.catalog_labels,
                source: workspace.source,
                owner,
                parent,
                message: workspace.message.as_deref(),
            },
        );
        return;
    }
    if let Some(work) = &mut workspace.work {
        let area = if work.is_host_view() {
            navigation::history_bar(frame, full, Destination::Host, &mut workspace.pointer)
        } else {
            full
        };
        if work.editing() {
            workspace.pointer.clear_frame();
        }
        work.draw(
            frame,
            area,
            workspace.pending.is_some(),
            workspace.message.as_deref(),
            &workspace.agents.catalog_labels,
        );
        return;
    }
    if let Some(navigator) = &mut workspace.prompt_nav {
        let scope = navigator.scope();
        if scope.worker.is_some() {
            navigator.set_owner_label(workspace.agents.catalog_labels.request_context(
                &WorkAnchor {
                    source: scope.source.clone(),
                    session: scope.session.clone(),
                    worker: scope.worker.clone(),
                    turn: None,
                },
            ));
        }
        if let Some(HistoryView {
            selection: HistorySelection::Session(session, _),
            ..
        }) = workspace.history.last()
        {
            // The session inspector owns its compact header; no repeated
            // global masthead above it.
            let area = full;
            inspector::draw_prompts(
                frame,
                area,
                session,
                navigator,
                inspector::Presentation {
                    labels: &workspace.agents.catalog_labels,
                    pending: workspace.pending.is_some(),
                    message: workspace.message.as_deref(),
                    archive: inspector_archive,
                    collision: inspector_collision,
                },
                &mut workspace.pointer,
            );
        } else {
            // The navigator renders its own status/search row; only the
            // shared key legend is added below.
            let [body, keys] =
                Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(full);
            navigator.draw(frame, body);
            frame.render_widget(
                Paragraph::new(crate::components::legend(
                    &navigator.hints_for(full.width),
                    keys,
                )),
                keys,
            );
        }
        return;
    }
    if workspace.history.is_empty()
        && full.width >= MIN_WIDTH
        && full.height >= MIN_HEIGHT
        && let Some(Change::Open(selection) | Change::Navigate(selection)) = &workspace.pending
        && let Some((title, inspector)) = pending_evidence_titles(selection)
    {
        // A destination change must show its own highlighted tab and loading
        // state immediately. Falling back to the roster for the whole read
        // makes a click or keypress look ignored on a large store.
        let area = navigation::history_bar(
            frame,
            full,
            navigation::destination(selection),
            &mut workspace.pointer,
        );
        evidence_view::loading(
            frame,
            area,
            title,
            inspector,
            workspace.pending_since.map(|since| since.elapsed()),
        );
        return;
    }
    if workspace.history.last().is_some_and(|view| {
        matches!(
            view.selection,
            HistorySelection::All(WorkspaceView::Overview)
        ) && !view.page.ui.help
    }) {
        draw_workspace_overview(frame, full, workspace);
        return;
    }
    let tab = workspace.inspector_tab();
    let focus = if workspace.history.is_empty() {
        None
    } else {
        Some(workspace.focus())
    };
    if let Some(view) = workspace.history.last_mut() {
        // Secondary views own their compact header: no repeated global
        // masthead strip above history screens.
        let mut area = full;
        if matches!(
            view.selection,
            HistorySelection::All(WorkspaceView::Activity)
        ) && let Some(progress) = workspace.backfill
            && area.height >= MIN_HEIGHT + 3
        {
            let [status, body] =
                Layout::vertical([Constraint::Length(3), Constraint::Min(1)]).areas(area);
            draw_backfill(frame, status, progress);
            area = body;
        }
        if focus == Some(keymap::Focus::HistorySearch) {
            workspace.pointer.clear_frame();
        }
        if let Some(picker) = &mut view.page.trace_picker {
            if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
                frame.render_widget(
                    Paragraph::new("Terminal too small · widen the window or press Esc")
                        .centered()
                        .style(theme::foreground(theme::palette().primary)),
                    area,
                );
                return;
            }
            let [body, footer] =
                Layout::vertical([Constraint::Min(1), Constraint::Length(3)]).areas(area);
            let items = picker.targets.iter().map(|target| {
                let worker = target
                    .worker_id
                    .as_deref()
                    .map_or_else(String::new, |worker| format!(" · worker {worker}"));
                let turn = target
                    .turn_id
                    .as_deref()
                    .map_or_else(String::new, |turn| format!(" · turn {turn}"));
                ListItem::new(format!(
                    "span {}  →  operation {} · source {} · session {}{}{}",
                    visible_text(&target.span_id),
                    visible_text(&target.operation_id),
                    visible_text(&target.source_id),
                    visible_text(&target.session_id),
                    worker,
                    turn,
                ))
            });
            frame.render_stateful_widget(
                List::new(items)
                    .block(panel("Select linked operation · trace spans"))
                    .highlight_symbol("› ")
                    .highlight_style(selection_style()),
                body,
                &mut picker.selection,
            );
            frame.render_widget(
                Paragraph::new("↑↓ choose span · Enter open operation · Esc back"),
                footer,
            );
            return;
        }
        if area.width >= MIN_WIDTH
            && area.height >= MIN_HEIGHT
            && let Some(selection) = &mut view.page.evaluation_picker
        {
            let [body, footer] =
                Layout::vertical([Constraint::Min(1), Constraint::Length(4)]).areas(area);
            let entries = &view.page.evaluation_traces;
            let items = entries.iter().map(|entry| {
                ListItem::new(format!(
                    "{}  {}",
                    entry.trace_id,
                    visible_text(entry.source_id.as_str())
                ))
            });
            let mut hints = Vec::new();
            if let Some(entry) = selection.selected().and_then(|index| entries.get(index)) {
                hints.push(Line::from(format!(
                    "Source {}",
                    visible_text(entry.source_id.as_str())
                )));
            }
            if let Some(message) = workspace.message.as_deref() {
                hints.push(Line::from(visible_text(message)));
            } else if workspace.pending.is_some() {
                hints.push(Line::from("Loading evaluation metadata…"));
            }
            hints.push(Line::from("↑↓ select · Enter evaluations · Esc back"));
            frame.render_stateful_widget(
                List::new(items)
                    .block(panel("Trace evaluations · loaded traces"))
                    .highlight_symbol("› ")
                    .highlight_style(selection_style()),
                body,
                selection,
            );
            frame.render_widget(Paragraph::new(hints).wrap(Wrap { trim: true }), footer);
            return;
        }
        if area.width >= MIN_WIDTH
            && area.height >= MIN_HEIGHT
            && let Some((kind, selection)) = &mut view.page.operation_picker
        {
            if let HistorySelection::ReviewEdits(session) = &view.selection {
                draw_review_edits(
                    frame,
                    ReviewEditView {
                        owner_label: &format!(
                            "{} · {}",
                            session.provider_label(),
                            workspace.agents.catalog_labels.session_name(session),
                        ),
                        entries: &view.page.operation_details,
                        older: view.page.ui.older_cursor().is_some(),
                        newer: !view.newer.is_empty(),
                        preview: view.page.review_edit_preview,
                        pending: workspace.pending.is_some(),
                        message: workspace.message.as_deref(),
                    },
                    selection,
                );
                return;
            }
            let [body, foot] =
                Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
            let items = view
                .page
                .operation_details
                .iter()
                .filter(|entry| entry.kind == *kind)
                .map(|entry| ListItem::new(visible_text(&entry.label)));
            frame.render_stateful_widget(
                List::new(items)
                    .block(panel(match kind {
                        OperationDetailKind::Mcp => "MCP operations",
                        OperationDetailKind::Edit => "File edits",
                        OperationDetailKind::Command => "Commands",
                    }))
                    .highlight_style(selection_style()),
                body,
                selection,
            );
            let footer = workspace
                .message
                .as_deref()
                .unwrap_or(if workspace.pending.is_some() {
                    "Checking content approval…"
                } else {
                    "↑↓ select · Enter reveal · Esc back"
                });
            frame.render_widget(Paragraph::new(visible_text(footer)), foot);
            return;
        }
        if area.width >= MIN_WIDTH
            && area.height >= MIN_HEIGHT
            && view.page.turn_picker.is_none()
            && let Some(analytics) = view.active_analytics_mut()
        {
            let loading = workspace
                .pending
                .as_ref()
                .is_some_and(|change| !matches!(change, Change::MetricHistory { cancelled: true }));
            analytics.draw(frame, area, loading, workspace.message.as_deref());
            return;
        }
        if area.width >= MIN_WIDTH
            && area.height >= MIN_HEIGHT
            && view.page.turn_picker.is_none()
            && let HistorySelection::Session(_, session_view) = &view.selection
            && inspector::Tab::from_view(*session_view).is_some()
        {
            view.page.ui.set_viewport(area.width, area.height);
            inspector::draw(
                frame,
                area,
                view,
                tab,
                inspector::Presentation {
                    labels: &workspace.agents.catalog_labels,
                    pending: workspace.pending.is_some(),
                    message: workspace.message.as_deref(),
                    archive: inspector_archive,
                    collision: inspector_collision,
                },
                &mut workspace.pointer,
            );
            if focus == Some(keymap::Focus::HistorySearch) {
                workspace.pointer.clear_frame();
            }
            return;
        }
        view.page.ui.set_viewport(area.width, area.height);
        let draw_findings = !view.page.ui.help
            && view.page.turn_picker.is_none()
            && area.width >= MIN_WIDTH
            && area.height >= MIN_HEIGHT
            && view.page.active_findings().is_some();
        if draw_findings {
            let [head, body, keys, _] = Layout::vertical([
                Constraint::Length(2),
                Constraint::Min(1),
                Constraint::Length(1),
                Constraint::Length(1),
            ])
            .areas(area);
            evidence_view::header(
                frame,
                &view.page.ui,
                head,
                (focus == Some(keymap::Focus::HistoryTable)).then_some(&mut workspace.pointer),
            );
            let browser = view
                .page
                .active_findings()
                .expect("selected findings browser exists");
            browser.draw(frame, body, &workspace.agents.catalog_labels);
            frame.render_widget(
                Paragraph::new(crate::components::legend(browser.hints(), keys)),
                keys,
            );
        } else if !view.page.ui.help
            && view.page.turn_picker.is_none()
            && area.width >= MIN_WIDTH
            && area.height >= MIN_HEIGHT
            && let Some(table) = view.page.operation_table.active(&view.page.ui)
        {
            let [nav, body, keys, _] = Layout::vertical([
                Constraint::Length(2),
                Constraint::Min(1),
                Constraint::Length(1),
                Constraint::Length(1),
            ])
            .areas(area);
            let [brand, tabs] =
                Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas(nav);
            let heading = match &view.selection {
                HistorySelection::Session(session, SessionView::Mcp) => {
                    let selected_name = workspace.agents.catalog_labels.session_name(session);
                    let parent_name = session.parent_session_id.as_deref().map(|parent_id| {
                        workspace
                            .agents
                            .catalog
                            .as_ref()
                            .and_then(|catalog| {
                                catalog.sessions.iter().find(|candidate| {
                                    candidate.harness_id == session.harness_id
                                        && candidate.session_id == parent_id
                                        && candidate.worker_id.is_none()
                                })
                            })
                            .map_or_else(
                                || "Parent session".into(),
                                |parent| {
                                    workspace
                                        .agents
                                        .catalog_labels
                                        .session_name(parent)
                                        .into_owned()
                                },
                            )
                    });
                    let child_count = workspace.agents.catalog.as_ref().map_or(0, |catalog| {
                        catalog
                            .sessions
                            .iter()
                            .filter(|candidate| {
                                candidate.harness_id == session.harness_id
                                    && candidate.parent_session_id.as_deref()
                                        == Some(session.session_id.as_str())
                            })
                            .count()
                    });
                    if area.width >= 96 {
                        format!(
                            " MCP · {}{} · {} visible children",
                            visible_text(&selected_name),
                            parent_name.map_or_else(String::new, |parent| {
                                format!(" · parent {}", visible_text(&parent))
                            }),
                            child_count
                        )
                    } else {
                        format!(" MCP · {}", visible_text(&selected_name))
                    }
                }
                HistorySelection::Session(session, mode) => {
                    let view_name = match mode {
                        SessionView::Overview => "session",
                        SessionView::Details => "details",
                        SessionView::Activity => "activity",
                        SessionView::Review => "review",
                        SessionView::Permissions => "permissions",
                        SessionView::Metrics => "metrics",
                        SessionView::Usage => "usage",
                        SessionView::Traces => "traces",
                        SessionView::Changes => "changes",
                        SessionView::Tools => "tools",
                        SessionView::Mcp => unreachable!("MCP has its own scoped heading"),
                    };
                    format!(" {view_name} · {}", visible_text(&session.display_name()))
                }
                _ => String::new(),
            };
            frame.render_widget(Paragraph::new(heading).style(heading_style()), brand);
            draw_view_bar(
                frame,
                &view.page.ui,
                tabs,
                (focus == Some(keymap::Focus::HistoryTable)).then_some(&mut workspace.pointer),
            );
            table.draw(
                frame,
                body,
                view.page.ui.selected_title().unwrap_or("Operations"),
            );
            let hint = if view.page.trace_return.is_some() && table.expanded() {
                "↑↓ scroll · Esc close detail · Esc return to trace"
            } else if view.page.trace_return.is_some() {
                "↑↓ select · Enter inspect · Esc return to trace"
            } else {
                table.key_hint()
            };
            frame.render_widget(Paragraph::new(crate::components::legend(hint, keys)), keys);
        } else {
            let evidence_footer = view.page.ui.selected_evidence().is_some();
            draw_at(
                frame,
                area,
                &view.page.ui,
                !view.newer.is_empty(),
                view.page
                    .turn_picker
                    .as_mut()
                    .map(|state| (view.page.turns.as_slice(), state)),
                Some(&workspace.agents.catalog_labels),
                (focus == Some(keymap::Focus::HistoryTable)).then_some(&mut workspace.pointer),
            );
            // The generic pane footer occupies two rows; this shell draws one
            // status row below. Evidence views keep their state/filter row so
            // a search draft stays visible while typing. Clear only the rows
            // this shell is about to replace.
            if area.height >= 2 {
                let stale_height = if evidence_footer { 1 } else { 2 };
                let stale = Rect::new(
                    area.x,
                    area.bottom() - stale_height,
                    area.width,
                    stale_height,
                );
                frame.render_widget(ratatui::widgets::Clear, stale);
            }
        }
        if area.height != 0 {
            let has_details = |kind| {
                view.page
                    .operation_details
                    .iter()
                    .any(|entry| entry.kind == kind)
            };
            let back_pages = keymap::hint(&[
                keymap::id::BACK,
                keymap::id::NEWER_PAGE,
                keymap::id::OLDER_PAGE,
            ]);
            let status = if let Some(error) = workspace.message.as_deref() {
                error.to_owned()
            } else if workspace.pending.is_some() {
                if workspace
                    .pending_since
                    .is_none_or(|since| since.elapsed() >= crate::components::state::LOADING_DELAY)
                {
                    "Loading history…".to_owned()
                } else {
                    String::new()
                }
            } else if draw_findings {
                let mut actions = vec![keymap::id::BACK];
                if !view.newer.is_empty() {
                    actions.push(keymap::id::NEWER_PAGE);
                }
                if view.page.ui.older_cursor().is_some() {
                    actions.push(keymap::id::OLDER_PAGE);
                }
                keymap::hint(&actions)
            } else if view.page.ui.evidence_inspection.is_some() {
                "↑↓ scroll · PgUp/PgDn page · Esc back".to_owned()
            } else if evaluation_details(view) && telemetry_details(view) {
                format!(
                    "{} · {} · {back_pages}",
                    keymap::hint(&[keymap::id::FILE_EDITS]),
                    keymap::hint(&[keymap::id::SEARCH])
                )
            } else if evaluation_details(view) || telemetry_details(view) {
                format!("{} · {back_pages}", keymap::hint(&[keymap::id::FILE_EDITS]))
            } else if let HistorySelection::Session(session, _) = &view.selection
                && view.page.reviewing()
            {
                if session.reviewed {
                    keymap::hint(&[
                        keymap::id::COPY,
                        keymap::id::EXPORT,
                        keymap::id::REVIEW_SAVE_TASK,
                        keymap::id::REVIEW_EXCERPT,
                        keymap::id::REVIEW_DRAFT,
                        keymap::id::REVIEW_REFRESH,
                        keymap::id::REVIEW_CONTROLS,
                        keymap::id::FILE_EDITS,
                        keymap::id::REVIEW_NOTES,
                        keymap::id::TRACES,
                        keymap::id::BACK,
                    ])
                } else {
                    keymap::hint(&[
                        keymap::id::COPY,
                        keymap::id::EXPORT,
                        keymap::id::REVIEW_SAVE_TASK,
                        keymap::id::REVIEW_EXCERPT,
                        keymap::id::REVIEW_DRAFT,
                        keymap::id::REVIEW_REFRESH,
                        keymap::id::REVIEW_CONTROLS,
                        keymap::id::MARK_REVIEWED,
                        keymap::id::FILE_EDITS,
                        keymap::id::REVIEW_NOTES,
                        keymap::id::TRACES,
                        keymap::id::BACK,
                    ])
                }
            } else if has_details(OperationDetailKind::Edit) {
                if has_details(OperationDetailKind::Mcp) {
                    format!(
                        "{} · {} · {back_pages}",
                        keymap::hint(&[keymap::id::FILE_EDITS]),
                        keymap::hint(&[keymap::id::MCP_PAYLOAD])
                    )
                } else {
                    format!("{} · {back_pages}", keymap::hint(&[keymap::id::FILE_EDITS]))
                }
            } else if has_details(OperationDetailKind::Mcp) {
                format!(
                    "{} · {back_pages}",
                    keymap::hint(&[keymap::id::MCP_PAYLOAD])
                )
            } else if has_details(OperationDetailKind::Command) {
                format!(
                    "{} · {back_pages}",
                    keymap::hint(&[keymap::id::COMMAND_PAYLOAD])
                )
            } else {
                back_pages
            };
            let footer = Rect::new(area.x, area.bottom().saturating_sub(1), area.width, 1);
            let status = if matches!(view.selection, HistorySelection::TurnReview(_))
                && workspace.message.is_none()
                && workspace.pending.is_none()
            {
                "Enter evidence · e file · P prompts · g permissions".to_owned()
            } else {
                status
            };
            let status = if !draw_findings
                && workspace.message.is_none()
                && workspace.pending.is_none()
                && view.page.ui.selected_evidence_has_references()
            {
                format!("# refs · {status}")
            } else {
                status
            };
            let status = if let Some(index) = view.page.review_control {
                format!(
                    "Review controls › {} · Tab/Shift+Tab · Enter · {status}",
                    REVIEW_CONTROLS
                        .get(index)
                        .map(|(label, _)| *label)
                        .unwrap_or("Earlier")
                )
            } else if view.show_evidence
                && workspace.message.is_none()
                && workspace.pending.is_none()
            {
                format!("B chart / series · {status}")
            } else {
                let failure = if workspace.message.is_none()
                    && workspace.pending.is_none()
                    && view.page.ui.selected_work_log_failure().is_some()
                {
                    " · N failure evidence"
                } else {
                    ""
                };
                format!("{status}{failure}")
            };
            if draw_findings && workspace.message.is_none() && workspace.pending.is_none() {
                // The findings browser owns its hint row; a second back/page
                // legend on the blank row below only repeats the same keys.
            } else if workspace.message.is_some()
                || workspace.pending.is_some()
                || status.starts_with("Loading history")
            {
                frame.render_widget(Paragraph::new(visible_text(&status)), footer);
            } else {
                frame.render_widget(
                    Paragraph::new(crate::components::legend(&status, footer)),
                    footer,
                );
            }
        }
        return;
    }
    if workspace.home.active && workspace.decision_review.is_some() {
        let area = frame.area();
        if let Some(review) = workspace.decision_review.as_mut() {
            review.set_viewport(area.width, area.height);
        }
        if let Some(review) = workspace.decision_review.as_ref() {
            evidence_inbox::decision_review::draw(frame, review);
        }
        return;
    }
    if workspace.home.active
        && workspace
            .decision_visits
            .as_ref()
            .is_some_and(|visits| visits.view == decision_visits::VisitView::Detail)
    {
        if let Some(visits) = workspace.decision_visits.as_ref() {
            decision_visits::draw(frame, visits);
        }
        return;
    }
    if workspace.home.active && workspace.decision_home.is_some() {
        let area = frame.area();
        if let Some(presenter) = workspace.decision_home.as_mut() {
            presenter.set_viewport(area.width, area.height);
            presenter.draw(frame);
        }
        draw_decision_home_overlays(frame, workspace);
        return;
    }
    if workspace.home.active
        && let Some(inbox) = workspace.inbox_state.as_mut()
    {
        let area = frame.area();
        inbox.set_viewport(area.width, area.height);
        evidence_inbox::draw(frame, inbox);
        return;
    }
    let notice = workspace
        .agents
        .catalog
        .as_ref()
        .and_then(|catalog| catalog.notice.as_deref());
    let message = workspace
        .message
        .as_deref()
        .or(notice)
        .map(str::to_owned)
        .or_else(|| workspace.first_visit.status_line());
    if workspace.home.active {
        workspace.home.frame_revision = Some(workspace.agents.home_revision);
        command_center::home::draw(
            frame,
            command_center::home::Presentation {
                agents: &workspace.agents,
                sections: &workspace.agents.home_sections,
                selected: workspace.home_position(),
                offset: &mut workspace.home.offset,
                source: workspace.source.label(),
                message: message.as_deref(),
            },
            &mut workspace.pointer,
        );
        return;
    }
    command_center::draw(
        frame,
        &mut workspace.agents,
        workspace.pending.is_some() || workspace.roster_refresh.is_some(),
        message.as_deref(),
        &mut workspace.pointer,
    );
}

struct RequestPresentation<'a> {
    labels: &'a command_center::CatalogLabels,
    source: WorkspaceSource,
    owner: Option<&'a RecordedSession>,
    parent: bool,
    message: Option<&'a str>,
}

fn draw_home_request(frame: &mut Frame, detail: &mut RequestDetail, view: RequestPresentation<'_>) {
    let area = frame.area();
    if area.width < 60 || area.height < 18 {
        theme::resize_notice(frame, "60×18 or larger");
        return;
    }
    let [header, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(area);
    frame.render_widget(
        Paragraph::new(format!(" Agenturm / Request · {}", view.source.label()))
            .style(heading_style()),
        header,
    );
    let request = &detail.request;
    let context = view.labels.request_context(&request.owner);
    let state = match detail.status {
        RequestLiveStatus::Pending | RequestLiveStatus::Incomplete => "Awaiting response",
        RequestLiveStatus::Working => "Working · request closed",
        RequestLiveStatus::ForReview => "For review · request closed",
        RequestLiveStatus::Resolved => "Request closed",
        RequestLiveStatus::ClosedUnobserved => "Request closed · decision unobserved",
    };
    let mut text = format!(
        "{}\n{}\n{}\n{}",
        context,
        command_center::request_label(request),
        state,
        age(request.timestamp)
    );
    if detail.coverage_incomplete {
        text.push_str("\nRequest history incomplete");
    }
    if let Some(command) = request.command.as_deref() {
        text.push_str("\n\nCommand\n");
        text.push_str(command);
    }
    if let Some(project) = view.owner.and_then(|owner| view.labels.project_name(owner)) {
        text.push_str(&format!("\n\nProject · {project}"));
    }
    if let Some(provider) = detail.actions.launch_label.as_deref() {
        let subject = view
            .owner
            .map(|owner| view.labels.session_name(owner))
            .unwrap_or("this session".into());
        text.push_str(&format!("\n\nOpen {subject} in {provider}"));
    } else if request.owner.worker.is_some() && !view.parent {
        text.push_str("\n\nNo recorded parent session is available.");
    }
    if let Some(message) = view.message {
        text.push_str(&format!("\n\n{message}"));
    }
    let width = usize::from(body.width.saturating_sub(2));
    let lines = text
        .lines()
        .flat_map(|line| {
            theme::wrap_cells(&visible_text(line), width)
                .into_iter()
                .map(|line| Line::from(format!(" {line}")))
        })
        .collect::<Vec<_>>();
    detail.scroll = detail.scroll.min(
        lines
            .len()
            .saturating_sub(usize::from(body.height))
            .min(u16::MAX as usize) as u16,
    );
    frame.render_widget(Paragraph::new(lines).scroll((detail.scroll, 0)), body);
    let mut actions = vec!["Esc back", "g permission history"];
    if detail.actions.locate {
        actions.push("l locate terminal");
    }
    if detail.actions.copy_resume {
        actions.push("c copy resume");
    }
    if view.parent {
        actions.push("p parent session");
    }
    if actions.len() < 3 {
        actions.push("↑↓ scroll");
        actions.push(": commands");
    }
    frame.render_widget(
        Paragraph::new(format!(" {}", actions.join(" · "))).style(label_style()),
        footer,
    );
}

fn recorded_state(row: &RecordedSession) -> &str {
    row.state.as_deref().unwrap_or("Unknown")
}

fn roster_cell(text: &str, width: u16) -> String {
    theme::clip_cells(text, usize::from(width))
}

pub(super) fn age(nanos: u64) -> String {
    if nanos == 0 {
        return "—".into();
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let elapsed = now.saturating_sub(Duration::from_nanos(nanos)).as_secs();
    match elapsed {
        0..=59 => "<1m ago".into(),
        60..=3599 => format!("{}m ago", elapsed / 60),
        3600..=86399 => format!("{}h ago", elapsed / 3600),
        _ => format!("{}d ago", elapsed / 86400),
    }
}

fn telemetry_details(view: &HistoryView) -> bool {
    !view.page.telemetry_spans.is_empty() && is_trace_view(view)
}

fn evaluation_details(view: &HistoryView) -> bool {
    !view.page.evaluation_traces.is_empty() && is_trace_view(view)
}

fn is_trace_view(view: &HistoryView) -> bool {
    matches!(
        view.selection,
        HistorySelection::All(WorkspaceView::Traces)
            | HistorySelection::Session(_, SessionView::Traces)
            | HistorySelection::McpTraces { .. }
    )
}

#[cfg(test)]
fn draw_agents(frame: &mut Frame, agents: &mut AgentList, pending: bool, message: Option<&str>) {
    command_center::draw(
        frame,
        agents,
        pending,
        message,
        &mut navigation::Pointer::default(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durable_roster_wakes_coalesce_until_the_next_roster_read() {
        let wake = RosterWakeSignal::default();
        wake.raise();
        let first = *wake.0.lock().unwrap();
        wake.raise();
        assert_eq!(wake.take(), first);
        assert!(first.is_some());
        assert!(wake.take().is_none());
    }

    #[test]
    fn durable_roster_wakes_leave_active_enrichment_running() {
        let (release, blocked) = mpsc::channel();
        std::thread::scope(|scope| {
            let (sender, _requests) = mpsc::channel();
            let wake = RosterWakeSignal::default();
            let mut runs = 0;
            let mut workspace = Workspace::new();
            workspace.refresh_after = Instant::now() + REFRESH_INTERVAL;
            workspace.readers = Some(WorkspaceReaders {
                foreground: reader::Reader::spawn(scope, |_, _| panic!("no foreground read")),
                refresh: reader::Reader::spawn_progressive(
                    scope,
                    move |request, cancel, publish| {
                        assert!(matches!(request, WorkspaceRequest::Sessions(None)));
                        runs += 1;
                        let mut row = session("harness.pi", "pending", "running", None);
                        if runs == 1 {
                            row.pending_status_known = false;
                            assert!(publish(WorkspaceResponse::Sessions(catalog(vec![
                                row.clone()
                            ]))));
                            blocked.recv_timeout(Duration::from_secs(5)).unwrap();
                            assert!(!cancel.load(Ordering::Acquire));
                            row.pending_status_known = true;
                            row.task_title = Some("Enriched task".into());
                        } else {
                            assert_eq!(runs, 2, "wake notifications should coalesce");
                            row.task_title = Some("Second refresh".into());
                        }
                        Ok(WorkspaceResponse::Sessions(catalog(vec![row])))
                    },
                ),
            });
            let complete = |workspace: &mut Workspace| {
                let result = workspace
                    .readers
                    .as_ref()
                    .unwrap()
                    .refresh
                    .wait_for_completion();
                assert!(workspace.accept_refresh(result));
            };

            wake.raise();
            assert!(workspace.refresh_roster_if_due(&sender, Some(&wake), false));
            let active = Arc::clone(&workspace.roster_refresh.as_ref().unwrap().0.0);
            wake.raise();
            assert!(!workspace.refresh_roster_if_due(&sender, Some(&wake), false));
            complete(&mut workspace);
            assert!(workspace.enriching_roster.is_some());
            assert!(!workspace.agents.current().unwrap().pending_status_known);
            for _ in 0..3 {
                wake.raise();
                assert!(!workspace.refresh_roster_if_due(&sender, Some(&wake), false));
                assert!(!active.load(Ordering::Acquire));
            }
            release.send(()).unwrap();
            complete(&mut workspace);
            assert_eq!(
                workspace.agents.current().unwrap().display_name(),
                "Enriched task"
            );

            assert!(workspace.refresh_roster_if_due(&sender, Some(&wake), false));
            complete(&mut workspace);
            assert_eq!(
                workspace.agents.current().unwrap().display_name(),
                "Second refresh"
            );
            assert!(!workspace.refresh_roster_if_due(&sender, Some(&wake), false));
        });
    }

    #[test]
    fn roster_enrichment_adds_pinned_attention_rows_without_replacing_the_page() {
        let mut agents = AgentList::default();
        let row = session("harness.pi", "selected", "running", None);
        let mut base = catalog(vec![row.clone()]);
        base.older = Some(SessionCursor {
            harness_id: row.harness_id.clone(),
            session_id: row.session_id.clone(),
            updated_at_unix_ns: row.updated_at_unix_ns,
            snapshot_id: row.snapshot_id,
        });
        agents.update(base.clone());
        agents.catalog.as_mut().unwrap().sessions[0].reviewed = true;
        let mut enriched = base.clone();
        let mut pin = session("harness.codex", "older-pending", "running", None);
        pin.snapshot_id = 10.into();
        enriched.sessions.push(pin);
        assert!(!agents.enrich(enriched.clone(), 1));
        enriched.sessions[1].snapshot_id = row.snapshot_id;
        assert!(agents.enrich(enriched, 1));
        let selected = agents.current().unwrap();
        assert_eq!(selected.session_id, row.session_id);
        assert!(selected.reviewed);
        let current = agents.catalog.as_ref().unwrap();
        assert_eq!(current.sessions.len(), 2);
        assert_eq!(current.older, base.older);
        assert!(AgentList::matches_base(current, &base, 1));
        assert!(agents.enrich(base, 1)); // An acknowledged request can lose its pin.
        assert_eq!(agents.catalog.as_ref().unwrap().sessions.len(), 1);
    }

    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn empty_initial_sessions_response_gets_only_one_fast_retry() {
        let mut refresh = InitialSessionsRefresh::default();

        assert_eq!(
            refresh.interval_after_response(true),
            INITIAL_EMPTY_SESSIONS_RETRY
        );
        assert_eq!(refresh.interval_after_response(true), REFRESH_INTERVAL);
        assert_eq!(refresh.interval_after_response(true), REFRESH_INTERVAL);
    }

    pub(super) fn session(
        source: &str,
        id: &str,
        state: &str,
        parent: Option<&str>,
    ) -> RecordedSession {
        RecordedSession {
            harness_id: source.into(),
            provider_display_name: None,
            session_id: id.into(),
            worker_id: None,
            task_title: None,
            native_context: None,
            project_path: None,
            project_origin: None,
            updated_at_unix_ns: 1,
            snapshot_id: 9.into(),
            state: Some(state.into()),
            reason: None,
            turn_id: None,
            worker_failures: Vec::new(),
            worker_failures_truncated: false,
            parent_session_id: parent.map(str::to_owned),
            relationship_kind: parent.map(|_| RelationshipKind::Delegated),
            review_version: ReviewVersion {
                receipt_sequence: 7,
                retained_observations: 2,
            },
            reviewed: false,
            review_status_known: true,
            pending_status_known: true,
            history_identity: None,
            pending_requests: Vec::new(),
            home_evidence: HomeEvidence::default(),
        }
    }

    pub(super) fn catalog(sessions: Vec<RecordedSession>) -> SessionCatalog {
        SessionCatalog {
            sessions,
            local_history_file: None,
            older: None,
            request_continuation: None,
            notice: None,
            local_day: 0..0, // Tests that exercise Today supply a calendar interval.
        }
    }

    fn catalog_at(sessions: Vec<RecordedSession>, day_start_unix_ns: u64) -> SessionCatalog {
        SessionCatalog {
            sessions,
            local_history_file: None,
            older: None,
            request_continuation: None,
            notice: None,
            local_day: day_start_unix_ns..day_start_unix_ns.saturating_add(86_400_000_000_000),
        }
    }

    pub(super) fn session_history_page(titles: &[&str]) -> HistoryPage {
        let panes = titles
            .iter()
            .enumerate()
            .map(|(index, title)| {
                let id =
                    agenturm_kernel::ExtensionId::parse(format!("app.session-{index}")).unwrap();
                let pane = agenturm_kernel::PaneModel {
                    title: (*title).into(),
                    rows: vec![MetricRow {
                        label: format!("{title} field"),
                        value: format!("{title} value"),
                    }],
                };
                (id, pane)
            })
            .collect::<std::collections::BTreeMap<_, _>>();
        let initial_pane = panes.keys().next().cloned();
        HistoryPage {
            features: Default::default(),
            history_identity: None,
            snapshot: Snapshot {
                panes,
                ..Snapshot::default()
            },
            turns: Vec::new(),
            initial_pane,
            review_pane: None,
            operation_details: Vec::new(),
            private_telemetry_history: None,
            operation_tables: Default::default(),
            evidence_tables: Default::default(),
        }
    }

    pub(super) fn empty_history_page() -> HistoryPage {
        HistoryPage {
            features: Default::default(),
            history_identity: None,
            snapshot: Snapshot::default(),
            turns: Vec::new(),
            initial_pane: None,
            review_pane: None,
            operation_details: Vec::new(),
            private_telemetry_history: None,
            operation_tables: Default::default(),
            evidence_tables: Default::default(),
        }
    }

    pub(super) fn press(
        workspace: &mut Workspace,
        sender: &mpsc::Sender<WorkspaceRequest>,
        code: KeyCode,
    ) -> bool {
        workspace.key(sender, event::KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn trace_span_picker_cancel_and_jump_restore_exact_filtered_origin() {
        let traces_id = ExtensionId::parse("app.session-traces").unwrap();
        let operations_id = ExtensionId::parse("app.session-operations").unwrap();
        let target = |span: &str, operation: &str, worker: &str, turn: &str| TraceOperationTarget {
            trace_id: "trace-2".into(),
            span_id: span.into(),
            source_id: "harness.codex".into(),
            session_id: "session-2".into(),
            worker_id: Some(worker.into()),
            turn_id: Some(turn.into()),
            operation_id: operation.into(),
        };
        let targets = vec![
            vec![target("span-a", "op-a", "worker-a", "turn-a")],
            vec![
                target("span-b", "op-b", "worker-b", "turn-b"),
                target("span-c", "op-c", "worker-c", "turn-c"),
            ],
            vec![target("span-d", "op-d", "worker-d", "turn-d")],
        ];
        let trace_rows = ["trace-1", "trace-2", "trace-3"]
            .into_iter()
            .map(|trace| EvidenceRow {
                cells: vec!["Ok".into(), trace.into(), "2".into(), "—".into()],
                details: vec![MetricRow {
                    label: "Trace".into(),
                    value: trace.into(),
                }],
            })
            .collect::<Vec<_>>();
        let mut trace_table = EvidenceSpec {
            title: "Traces",
            inspector: "Trace details",
            columns: &[("Status", 10), ("Trace", 34), ("Spans", 8), ("Tokens", 10)],
            empty: "No traces",
        }
        .table(trace_rows);
        trace_table.operation_targets = targets;

        let operations = [
            ("op-a", "worker-a", "turn-a"),
            ("op-b", "worker-b", "turn-b"),
            ("op-c", "worker-c", "turn-c"),
            ("op-d", "worker-d", "turn-d"),
        ]
        .into_iter()
        .map(|(operation, worker, turn)| OperationRow {
            time: "Recorded".into(),
            server: None,
            tool: operation.into(),
            activity: vec![],
            result: Some("succeeded".into()),
            latency: None,
            evidence: vec![MetricRow {
                label: "Operation detail".into(),
                value: operation.into(),
            }],
            mcp_event: None,
            identity: Some(OperationIdentity {
                source_id: "harness.codex".into(),
                session_id: "session-2".into(),
                worker_id: Some(worker.into()),
                turn_id: Some(turn.into()),
                operation_id: operation.into(),
            }),
        })
        .collect();

        let mut page = empty_history_page();
        page.snapshot.panes.insert(
            traces_id.clone(),
            agenturm_kernel::PaneModel {
                title: "Traces".into(),
                rows: vec![
                    MetricRow {
                        label: "Trace".into(),
                        value: "trace-1".into(),
                    },
                    MetricRow {
                        label: "Trace".into(),
                        value: "trace-2".into(),
                    },
                    MetricRow {
                        label: "Trace".into(),
                        value: "trace-3".into(),
                    },
                ],
            },
        );
        page.snapshot.panes.insert(
            operations_id.clone(),
            agenturm_kernel::PaneModel {
                title: "Operations".into(),
                rows: Vec::new(),
            },
        );
        page.initial_pane = Some(traces_id.clone());
        page.evidence_tables.insert(traces_id, trace_table);
        page.operation_tables.insert(operations_id, operations);

        let mut workspace = Workspace::new();
        workspace.history.push(HistoryView::new(
            HistorySelection::All(WorkspaceView::Operations),
            page,
        ));
        let (sender, _) = mpsc::channel();
        {
            let view = workspace.history.last_mut().unwrap();
            view.page.ui.set_viewport(120, 32);
            assert!(view.page.ui.evidence_filter_key(KeyCode::Char('/')));
            for ch in "trace".chars() {
                assert!(view.page.ui.evidence_filter_key(KeyCode::Char(ch)));
            }
            assert!(view.page.ui.evidence_filter_key(KeyCode::Enter));
        }
        assert!(!press(&mut workspace, &sender, KeyCode::Down));
        {
            let view = workspace.history.last().unwrap();
            assert_eq!(view.page.ui.selected_title(), Some("Traces"));
            assert_eq!(view.page.ui.scroll, 1);
            assert_eq!(
                view.page.ui.selected_evidence_export().unwrap().1.cells[1],
                "trace-2"
            );
        }

        assert!(!press(&mut workspace, &sender, KeyCode::Char('o')));
        let mut terminal = Terminal::new(TestBackend::new(120, 32)).unwrap();
        terminal
            .draw(|frame| draw_workspace(frame, &mut workspace))
            .unwrap();
        let picker = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        for label in [
            "span span-b",
            "operation op-b",
            "source harness.codex",
            "session session-2",
            "worker worker-b",
            "turn turn-b",
        ] {
            assert!(
                picker.contains(label),
                "missing {label} from picker:\n{picker}"
            );
        }
        assert!(!press(&mut workspace, &sender, KeyCode::Down));
        assert!(!press(&mut workspace, &sender, KeyCode::Esc));
        {
            let view = workspace.history.last().unwrap();
            assert_eq!(view.page.ui.selected_title(), Some("Traces"));
            assert_eq!(view.page.ui.scroll, 1);
            assert_eq!(
                view.page.ui.selected_evidence_export().unwrap().1.cells[1],
                "trace-2"
            );
            assert!(
                view.page
                    .ui
                    .evidence_filter_label()
                    .unwrap()
                    .contains("trace")
            );
        }

        assert!(!press(&mut workspace, &sender, KeyCode::Char('o')));
        assert!(!press(&mut workspace, &sender, KeyCode::Down));
        assert!(!press(&mut workspace, &sender, KeyCode::Enter));
        {
            let view = workspace.history.last().unwrap();
            assert_eq!(view.page.ui.selected_title(), Some("Operations"));
            assert_eq!(
                view.page
                    .operation_table
                    .active_ref(&view.page.ui)
                    .unwrap()
                    .selected_row()
                    .unwrap()
                    .identity
                    .as_ref()
                    .unwrap()
                    .operation_id,
                "op-c"
            );
        }
        assert!(!press(&mut workspace, &sender, KeyCode::Enter));
        assert!(
            workspace
                .history
                .last()
                .unwrap()
                .page
                .operation_table
                .active_ref(&workspace.history.last().unwrap().page.ui)
                .unwrap()
                .expanded()
        );
        assert!(!press(&mut workspace, &sender, KeyCode::Esc));
        assert!(
            !workspace
                .history
                .last()
                .unwrap()
                .page
                .operation_table
                .active_ref(&workspace.history.last().unwrap().page.ui)
                .unwrap()
                .expanded()
        );
        assert!(!press(&mut workspace, &sender, KeyCode::Esc));
        let view = workspace.history.last().unwrap();
        assert_eq!(view.page.ui.selected_title(), Some("Traces"));
        assert_eq!(view.page.ui.scroll, 1);
        assert_eq!(
            view.page.ui.selected_evidence_export().unwrap().1.cells[1],
            "trace-2"
        );
        assert!(
            view.page
                .ui
                .evidence_filter_label()
                .unwrap()
                .contains("trace")
        );
    }

    #[test]
    fn review_session_edits_keep_the_pinned_occurrence_and_return_to_decisions() {
        let (sender, requests) = mpsc::channel();
        let private_session = "b47a20e9-408a-403a-a897-e223c73d823d";
        let digest = "5c92e17add8a01f63d957b32b5cd8240f898fb3231af8157bf45126a99caa13e";
        let authored_path = "src/67db5441-ef46-48ba-98de-d9cee5fd79f9.rs";
        let mut session = session("harness.codex.fixture", private_session, "completed", None);
        session.task_title = Some("Route cleanup".into());
        session.history_identity = Some("review-history".into());
        let pane = ExtensionId::parse("app.session-review").unwrap();
        let mut review = empty_history_page();
        review.snapshot.history_snapshot_id = session.snapshot_id;
        review.history_identity = session.history_identity.clone();
        review.initial_pane = Some(pane.clone());
        review.review_pane = Some(pane.clone());
        review.snapshot.panes.insert(
            pane,
            agenturm_kernel::PaneModel {
                title: "Review".into(),
                rows: Vec::new(),
            },
        );
        let mut workspace = Workspace::new();
        workspace.history.push(HistoryView::new(
            HistorySelection::Session(session.clone(), SessionView::Review),
            review,
        ));
        press(&mut workspace, &sender, KeyCode::Char('e'));
        assert!(matches!(requests.try_recv(), Ok(WorkspaceRequest::History {
            selection: HistorySelection::ReviewEdits(row), before: None, ..
        }) if *row == session));

        let mut page = empty_history_page();
        page.history_identity = session.history_identity.clone();
        page.snapshot.history_snapshot_id = session.snapshot_id;
        page.snapshot.observations_truncated = true;
        let cursor = ObservationPosition {
            observed_at_unix_ns: 5,
            harness_id: session.harness_id.clone(),
            event_id: "first-unrelated".into(),
            revision: 0,
            snapshot_id: session.snapshot_id,
        };
        page.features.continuation = Some(Box::new(cursor.clone()));
        workspace.finish(Ok(WorkspaceResponse::History(page)));
        let mut terminal = Terminal::new(TestBackend::new(60, 18)).unwrap();
        terminal
            .draw(|frame| draw_workspace(frame, &mut workspace))
            .unwrap();
        let rendered = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(rendered.contains("No eligible edits in this range"));
        assert!(rendered.contains("Route cleanup") && rendered.contains("] older"));
        assert!(!rendered.contains(private_session) && !rendered.contains("Snapshot 9"));
        press(&mut workspace, &sender, KeyCode::Char(']'));
        assert!(matches!(requests.try_recv(), Ok(WorkspaceRequest::History {
            selection: HistorySelection::ReviewEdits(row), before: Some(before), ..
        }) if *row == session && before == cursor));

        let mut page = empty_history_page();
        page.history_identity = session.history_identity.clone();
        page.snapshot.history_snapshot_id = session.snapshot_id;
        page.features.review_edit_preview = true;
        page.operation_details = [("turn-b", "edit-b", 4), ("turn-a", "edit-a", 2)]
            .into_iter()
            .map(|(turn, event, revision)| OperationDetailEntry {
                kind: OperationDetailKind::Edit,
                source_id: session.harness_id.clone(),
                session_id: session.session_id.clone(),
                worker_id: session.worker_id.clone(),
                turn_id: turn.into(),
                event_id: event.into(),
                revision,
                operation_id: digest.into(),
                label: authored_path.into(),
            })
            .collect();
        workspace.finish(Ok(WorkspaceResponse::History(page)));
        press(&mut workspace, &sender, KeyCode::Down);
        press(&mut workspace, &sender, KeyCode::Enter);
        assert!(matches!(requests.try_recv(), Ok(WorkspaceRequest::Work(
            WorkCommand::RevealReviewEdit(entry, _)
        )) if entry.operation.event_id == "edit-a" && entry.operation.turn_id == "turn-a"
            && entry.operation.revision == 2 && entry.operation.source_id == session.harness_id
            && entry.operation.session_id == session.session_id && entry.snapshot_id == session.snapshot_id
            && Some(&entry.history_identity) == session.history_identity.as_ref()));
        workspace.finish(Err(format!(
            "Could not read {private_session} · digest {digest}"
        )));
        terminal
            .draw(|frame| draw_workspace(frame, &mut workspace))
            .unwrap();
        let rendered = terminal.backend().to_string();
        assert!(rendered.contains(authored_path), "{rendered}");
        assert!(
            rendered.contains("Could not load the selected history"),
            "{rendered}"
        );
        for private in [private_session, digest, &digest[..8], "turn-a", "edit-a"] {
            assert!(!rendered.contains(private), "{rendered}");
        }
        assert_eq!(
            workspace
                .history
                .last()
                .unwrap()
                .page
                .operation_picker
                .as_ref()
                .unwrap()
                .1
                .selected(),
            Some(1)
        );
        assert!(workspace.loaded_view().is_none());
        press(&mut workspace, &sender, KeyCode::Esc);
        assert!(workspace.history.last().unwrap().page.reviewing());
        press(&mut workspace, &sender, KeyCode::Char('n'));
        assert!(matches!(requests.try_recv(), Ok(WorkspaceRequest::Work(
            WorkCommand::ReviewNotes(row)
        )) if row == session));
    }

    #[test]
    fn fully_hidden_review_page_keeps_exact_older_continuation() {
        let (sender, requests) = mpsc::channel();
        let mut workspace = Workspace::new();
        let mut page = empty_history_page();
        page.snapshot.observations_truncated = true;
        page.snapshot.history_snapshot_id = 8.into();
        let continuation = ObservationPosition {
            observed_at_unix_ns: 50,
            harness_id: "harness.codex.review-1".into(),
            event_id: "internal-review-1".into(),
            revision: 0,
            snapshot_id: page.snapshot.history_snapshot_id,
        };
        page.features.continuation = Some(Box::new(continuation.clone()));
        workspace.history.push(HistoryView::new(
            HistorySelection::All(WorkspaceView::Activity),
            page,
        ));
        press(&mut workspace, &sender, keymap::OLDER);
        assert!(matches!(requests.try_recv(), Ok(WorkspaceRequest::History {
            selection: HistorySelection::All(WorkspaceView::Activity),
            before: Some(cursor),
            include_reviews: false,
        }) if cursor == continuation));
    }

    #[test]
    fn internal_review_visibility_is_explicit_and_does_not_change_selected_agent() {
        let (sender, requests) = mpsc::channel();
        let mut workspace = Workspace::new();
        let selected = session("harness.codex", "selected", "waiting", None);
        workspace.agents.update(catalog(vec![selected.clone()]));
        press(&mut workspace, &sender, KeyCode::Char('2'));
        assert!(matches!(
            requests.try_recv(),
            Ok(WorkspaceRequest::History {
                include_reviews: false,
                ..
            })
        ));
        workspace.finish(Ok(WorkspaceResponse::History(empty_history_page())));
        press(&mut workspace, &sender, KeyCode::Char('v'));
        assert!(matches!(
            requests.try_recv(),
            Ok(WorkspaceRequest::ReviewVisibility(true))
        ));
        assert!(!workspace.include_reviews);
        workspace.finish(Ok(WorkspaceResponse::ReviewVisibility(true)));
        let (reload, change) = workspace.deferred_request.take().unwrap();
        assert!(matches!(
            reload,
            WorkspaceRequest::History {
                include_reviews: true,
                selection: HistorySelection::All(WorkspaceView::Activity),
                ..
            }
        ));
        assert!(workspace.history.is_empty());
        assert_eq!(workspace.agents.current(), Some(&selected));
        workspace.request(&sender, reload, change);
        workspace.finish(Ok(WorkspaceResponse::History(empty_history_page())));
        assert!(workspace.include_reviews);
    }

    #[test]
    fn metric_read_cancellation_and_export_keep_the_current_scope() {
        use agenturm_kernel::metric::{MetricKind, MetricSeries, MetricTemporality};
        use agenturm_kernel::retained_history::{
            MetricHistoryPage, MetricHistoryQuery, MetricSeriesEntry, MetricSeriesKey,
        };
        let (sender, requests) = mpsc::channel();
        let snapshot = 5.into();
        let source = ExtensionId::parse("otlp.fixture").unwrap();
        let key = MetricSeriesKey {
            source_id: source,
            series_id: "1".repeat(64),
        };
        let series = MetricSeries {
            id: key.series_id.clone(),
            name: "fixture.latency".into(),
            unit: "ms".into(),
            service: None,
            scope: None,
            kind: MetricKind::Gauge,
            temporality: MetricTemporality::Unspecified,
            monotonic: None,
        };
        let mut page = empty_history_page();
        page.snapshot.history_snapshot_id = snapshot;
        page.features.metric_history = Some(Box::new(MetricHistoryPage::Series {
            snapshot_id: snapshot,
            rows: vec![MetricSeriesEntry {
                key: key.clone(),
                series,
                latest_unix_ns: 20,
                description: None,
                latest_value: None,
            }],
            next: None,
        }));
        let mut workspace = Workspace::new();
        workspace.history.push(HistoryView::new(
            HistorySelection::All(WorkspaceView::Metrics),
            page,
        ));
        assert_eq!(
            workspace.loaded_view().unwrap().rows[0].label,
            "fixture.latency"
        );
        press(&mut workspace, &sender, KeyCode::Char('/'));
        for ch in "historical description".chars() {
            press(&mut workspace, &sender, KeyCode::Char(ch));
        }
        assert!(requests.try_recv().is_err());
        press(&mut workspace, &sender, KeyCode::Enter);
        assert!(
            matches!(requests.try_recv(), Ok(WorkspaceRequest::MetricHistory(query))
            if matches!(query.as_ref(), MetricHistoryQuery::Series {
                search: Some(search), snapshot_id: Some(at), after: None, ..
            } if search == "historical description" && *at == snapshot))
        );
        press(&mut workspace, &sender, KeyCode::Esc);
        workspace.finish(Err("Cancelled search must not replace the catalog".into()));
        assert!(workspace.message.is_none());
        assert_eq!(
            workspace.loaded_view().unwrap().rows[0].label,
            "fixture.latency"
        );
        press(&mut workspace, &sender, KeyCode::Enter);
        assert!(
            matches!(requests.try_recv(), Ok(WorkspaceRequest::MetricHistory(query))
            if matches!(query.as_ref(), MetricHistoryQuery::Points { series, snapshot_id, .. } if series == &key && *snapshot_id == snapshot))
        );
        press(&mut workspace, &sender, KeyCode::Esc);
        assert_eq!(workspace.history.len(), 1);
        workspace.finish(Err("Cancelled read must not replace the view".into()));
        assert!(workspace.message.is_none());
        assert_eq!(
            workspace.loaded_view().unwrap().title,
            "Metrics · OTLP series"
        );
        press(&mut workspace, &sender, KeyCode::Char('B'));
        assert_eq!(workspace.loaded_view().unwrap().title, "Metrics");
        press(&mut workspace, &sender, KeyCode::Char('B'));
        assert_eq!(
            workspace.loaded_view().unwrap().rows[0].label,
            "fixture.latency"
        );
    }

    #[test]
    fn mcp_trace_open_pins_the_selected_call_and_returns_to_it() {
        let (sender, requests) = mpsc::channel();
        let source = "harness.codex";
        let pane = ExtensionId::parse("app.workspace-mcp").unwrap();
        let snapshot = 8.into();
        let mut page = empty_history_page();
        page.snapshot.history_snapshot_id = snapshot;
        page.snapshot.panes.insert(
            pane.clone(),
            agenturm_kernel::PaneModel {
                title: "MCP".into(),
                rows: Vec::new(),
            },
        );
        page.initial_pane = Some(pane.clone());
        page.operation_tables.insert(
            pane,
            [("event-1", 13), ("event-2", 5)]
                .into_iter()
                .map(|(event, revision)| OperationRow {
                    time: "Recorded".into(),
                    server: Some("fixture".into()),
                    tool: "call".into(),
                    activity: vec![],
                    result: None,
                    latency: None,
                    evidence: Vec::new(),
                    mcp_event: Some((source.into(), event.into(), revision)),
                    identity: None,
                })
                .collect(),
        );
        let mut workspace = Workspace::new();
        workspace.history.push(HistoryView::new(
            HistorySelection::All(WorkspaceView::Mcp),
            page,
        ));
        press(&mut workspace, &sender, KeyCode::Down);
        press(&mut workspace, &sender, KeyCode::Char('t'));
        let WorkspaceRequest::History { selection, .. } = requests.try_recv().unwrap() else {
            panic!("MCP traces query")
        };
        assert!(
            matches!(&selection, HistorySelection::McpTraces { source_id, event_id, revision: 13, snapshot_id }
            if source_id.as_str() == source && event_id == "event-1" && *snapshot_id == snapshot)
        );
        workspace.finish(Ok(WorkspaceResponse::History(empty_history_page())));
        assert_eq!(workspace.history.len(), 2);
        press(&mut workspace, &sender, KeyCode::Esc);
        press(&mut workspace, &sender, KeyCode::Char('t'));
        assert!(
            matches!(requests.try_recv(), Ok(WorkspaceRequest::History { selection: HistorySelection::McpTraces { event_id, revision: 13, .. }, .. }) if event_id == "event-1")
        );
        workspace.finish(Ok(WorkspaceResponse::History(empty_history_page())));
        assert!(!press(&mut workspace, &sender, KeyCode::Esc));
        assert!(!press(&mut workspace, &sender, KeyCode::Char('/')));
        for ch in "query type".chars() {
            assert!(!press(&mut workspace, &sender, KeyCode::Char(ch)));
        }
        assert!(requests.try_recv().is_err());
        assert!(!press(&mut workspace, &sender, KeyCode::Enter));
        assert!(matches!(
            requests.try_recv(),
            Ok(WorkspaceRequest::History {
                selection: HistorySelection::McpSearch {
                    scope: McpSearchScope::All,
                    query,
                    snapshot_id,
                },
                before: None,
                ..
            }) if query == "query type" && snapshot_id == snapshot
        ));
        workspace.finish(Ok(WorkspaceResponse::History(empty_history_page())));
        assert_eq!(workspace.history.len(), 2);
        assert!(!press(&mut workspace, &sender, KeyCode::Esc));
        assert!(!press(&mut workspace, &sender, KeyCode::Char('t')));
        assert!(matches!(
            requests.try_recv(),
            Ok(WorkspaceRequest::History {
                selection: HistorySelection::McpTraces { event_id, revision: 13, .. },
                ..
            }) if event_id == "event-1"
        ));
    }

    #[test]
    fn attention_shortcut_pins_the_selected_source_and_seen_does_not_resolve() {
        let mut workspace = Workspace::new();
        let mut selected = session("harness.pi", "same", "paused", None);
        selected.history_identity = Some("history".into());
        let request = RequestEntry {
            owner: WorkAnchor::from(&selected),
            event_id: "approval".into(),
            revision: 2,
            timestamp: 1,
            reason: "codex_approval_request".into(),
            kind: None,
            command: None,
            seen: false,
            proof: RequestProof {
                snapshot_id: selected.snapshot_id,
                history_identity: selected.history_identity.clone(),
            },
        };
        selected.pending_requests.push(request.clone());
        workspace.agents.update(catalog(vec![
            session("harness.codex", "same", "paused", None),
            selected,
        ]));
        let (sender, requests) = mpsc::channel();
        assert_eq!(workspace.agents.current().unwrap().harness_id, "harness.pi");
        assert!(!press(&mut workspace, &sender, KeyCode::Char('X')));
        assert!(
            matches!(requests.try_recv(), Ok(WorkspaceRequest::Work(WorkCommand::SessionAttention(row))) if row.harness_id == "harness.pi" && row.session_id == "same")
        );
        workspace.finish(Ok(WorkspaceResponse::Work(WorkResult::Seen(request))));
        let row = workspace.agents.current().unwrap();
        assert_eq!(row.state.as_deref(), Some("paused"));
        assert_eq!(row.pending_requests.len(), 1);
        assert!(row.pending_requests[0].seen);
    }

    #[test]
    fn shutdown_signals_an_active_load_and_skips_queued_requests() {
        let stop = AtomicBool::new(false);
        let (request, requests) = mpsc::channel();
        let (send, results) = mpsc::channel();
        let (started, first_started) = mpsc::channel();
        let (release, wait_for_exit) = mpsc::channel();
        request.send(WorkspaceRequest::Sessions(None)).unwrap();
        request.send(WorkspaceRequest::Sessions(None)).unwrap();
        drop(request);
        std::thread::scope(|scope| {
            let stop = &stop;
            scope.spawn(move || {
                load_workspace_requests(requests, send, stop, |_| {
                    started.send(()).unwrap();
                    if wait_for_exit.recv_timeout(Duration::from_secs(5)).is_err() {
                        return Err("test exit signal not received".into());
                    }
                    assert!(stop.load(Ordering::Acquire));
                    Ok(WorkspaceResponse::ReviewSaved)
                });
            });
            first_started.recv_timeout(Duration::from_secs(5)).unwrap();
            drop(StopWorkspaceLoader(stop));
            release.send(()).unwrap();
        });
        assert!(matches!(
            results.try_recv(),
            Ok(Ok(WorkspaceResponse::ReviewSaved))
        ));
        assert!(matches!(
            results.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
        assert!(matches!(
            first_started.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
    }

    #[test]
    fn retry_changes_only_the_requested_receipt_without_moving_the_workflow_cursor() {
        use agenturm_kernel::workflow_notifications::{WorkflowDelivery, WorkflowDeliveryState};

        let selected = RequestEntry {
            owner: WorkAnchor {
                source: "harness.codex.fixture".into(),
                session: "fixture-session".into(),
                worker: None,
                turn: Some("fixture-turn".into()),
            },
            event_id: "selected-approval".into(),
            revision: 3,
            timestamp: 1,
            reason: "approval".into(),
            seen: false,
            proof: RequestProof {
                snapshot_id: 99.into(),
                history_identity: Some("fixture-history".into()),
            },
            command: None,
            kind: None,
        };
        let mut sibling = selected.clone();
        sibling.event_id = "sibling-approval".into();
        let delivery = WorkflowDelivery {
            authority: WorkflowNotificationAuthority {
                history_identity: "fixture-history".into(),
                snapshot_id: 99.into(),
            },
            key: [1; 32],
            policy_revision: 7,
            attempt: 1,
            state: WorkflowDeliveryState::Failed,
        };
        let mut sibling_delivery = delivery.clone();
        sibling_delivery.key = [2; 32];
        let mut workspace = Workspace::new();
        workspace.work = Some(Workbench::new(
            WorkResult::Workflow {
                items: vec![sibling.clone(), selected.clone()],
                partial: false,
                deliveries: vec![
                    (sibling, sibling_delivery.clone()),
                    (selected, delivery.clone()),
                ],
            },
            None,
        ));
        let (sender, requests) = mpsc::channel();
        let retry = |workspace: &mut Workspace| {
            press(workspace, &sender, KeyCode::Char('T'));
            match requests.try_recv() {
                Ok(WorkspaceRequest::Work(WorkCommand::RetryWorkflow {
                    authority,
                    key,
                    expected_revision,
                    expected_attempt,
                })) => Some((authority, key, expected_revision, expected_attempt)),
                Err(mpsc::TryRecvError::Empty) => None,
                _ => panic!("unexpected request"),
            }
        };
        let response = |delivery: WorkflowDelivery| {
            Ok(WorkspaceResponse::Work(
                WorkResult::WorkflowDeliveryUpdated(delivery),
            ))
        };
        let expected = |attempt| {
            Some((
                delivery.authority.clone(),
                delivery.key,
                delivery.policy_revision,
                attempt,
            ))
        };
        press(&mut workspace, &sender, KeyCode::Down);
        workspace.pending = Some(Change::Work(None));
        let mut compact = Terminal::new(TestBackend::new(60, 18)).unwrap();
        compact
            .draw(|frame| draw_workspace(frame, &mut workspace))
            .unwrap();
        assert!(compact.backend().to_string().contains("Delivery Failed"));
        workspace.finish(response(delivery.clone()));
        assert_eq!(retry(&mut workspace), expected(1));
        sibling_delivery.attempt = 2;
        workspace.finish(response(sibling_delivery.clone()));
        assert_eq!(retry(&mut workspace), expected(1));
        let mut next_failure = delivery.clone();
        next_failure.attempt = 2;
        let mut stale = next_failure.clone();
        stale.authority.snapshot_id = 98.into();
        workspace.finish(response(stale));
        assert_eq!(retry(&mut workspace), expected(1));
        let mut stale = next_failure.clone();
        stale.policy_revision -= 1;
        workspace.finish(response(stale));
        assert_eq!(retry(&mut workspace), expected(1));
        workspace.finish(response(delivery.clone()));
        assert_eq!(retry(&mut workspace), expected(1));
        let mut ahead = next_failure.clone();
        ahead.attempt += 1;
        workspace.finish(response(ahead));
        assert_eq!(retry(&mut workspace), expected(1));
        workspace.finish(response(next_failure.clone()));
        assert_eq!(retry(&mut workspace), expected(2));
        workspace.finish(response(next_failure.clone()));
        assert_eq!(retry(&mut workspace), expected(2));
        next_failure.attempt = 3;
        next_failure.state = WorkflowDeliveryState::Delivered;
        workspace.finish(response(next_failure));
        assert_eq!(
            workspace.message.as_deref(),
            Some("Notification retry · Delivered")
        );
        assert_eq!(retry(&mut workspace), None);
        compact
            .draw(|frame| draw_workspace(frame, &mut workspace))
            .unwrap();
        assert!(compact.backend().to_string().contains("Delivery Delivered"));
        press(&mut workspace, &sender, KeyCode::Up);
        assert_eq!(
            retry(&mut workspace),
            Some((
                sibling_delivery.authority,
                sibling_delivery.key,
                sibling_delivery.policy_revision,
                1,
            ))
        );
    }

    #[test]
    fn workflow_resume_copies_only_the_exact_requested_row_and_preserves_selection() {
        let selected = RequestEntry {
            owner: WorkAnchor {
                source: "harness.codex.fixture".into(),
                session: "fixture-session".into(),
                worker: None,
                turn: Some("fixture-turn".into()),
            },
            event_id: "selected-approval".into(),
            revision: 3,
            timestamp: 1,
            reason: "approval".into(),
            seen: false,
            proof: RequestProof {
                snapshot_id: 99.into(),
                history_identity: Some("fixture-history".into()),
            },
            command: None,
            kind: None,
        };
        let mut sibling = selected.clone();
        sibling.owner.source = "harness.codex.sibling".into();
        sibling.revision = 4;
        let response = |request| {
            Ok(WorkspaceResponse::Work(WorkResult::WorkflowResume(
                Box::new(crate::WorkflowResume {
                    request,
                    runtime: crate::ResumeRuntime::Codex,
                }),
            )))
        };
        let (sender, requests) = mpsc::channel();
        let request = |workspace: &mut Workspace| {
            assert!(!press(workspace, &sender, KeyCode::Char('c')));
            let WorkspaceRequest::Work(WorkCommand::WorkflowResume(item)) =
                requests.try_recv().unwrap()
            else {
                panic!("expected exact native resume request");
            };
            item
        };
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut workspace = Workspace::new();
            workspace.work = Some(Workbench::new(
                WorkResult::Workflow {
                    items: vec![sibling.clone(), selected.clone()],
                    partial: false,
                    deliveries: Vec::new(),
                },
                None,
            ));
            assert!(!press(&mut workspace, &sender, KeyCode::Down));
            assert_eq!(request(&mut workspace), selected);
            assert!(!press(&mut workspace, &sender, KeyCode::Up));
            workspace.finish(response(sibling.clone()));
            assert!(workspace.view_io.clipboard.is_none());
            assert!(!press(&mut workspace, &sender, KeyCode::Down));
            assert_eq!(request(&mut workspace), selected);
            let mut wrong_proof = selected.clone();
            wrong_proof.proof.snapshot_id = 100.into();
            workspace.finish(response(wrong_proof));
            assert!(workspace.view_io.clipboard.is_none());
            assert_eq!(request(&mut workspace), selected);
            workspace.finish(response(selected.clone()));
            let expected = crate::loaded_view::prepare_clipboard_copy(
                Some("codex resume fixture-session"),
                &workspace.view_io.clipboard_cancel,
                workspace.view_io.clipboard_policy,
            )
            .unwrap();
            assert_eq!(
                workspace.view_io.clipboard.take().map(|copy| copy.delivery),
                Some(expected)
            );
            terminal
                .draw(|frame| draw_workspace(frame, &mut workspace))
                .unwrap();
            let display = terminal.backend().to_string();
            assert!(display.contains("Native resume command"));
            assert!(display.contains("codex resume fixture-session"));
            assert!(!press(&mut workspace, &sender, KeyCode::Down));
            assert!(!press(&mut workspace, &sender, KeyCode::Esc));
            assert_eq!(request(&mut workspace), selected);
            assert!(!press(&mut workspace, &sender, KeyCode::Esc));
            workspace.finish(response(selected.clone()));
            assert!(workspace.view_io.clipboard.is_none());
        }
    }

    #[test]
    fn finding_source_uses_the_exact_occurrence_and_redacts_before_return() {
        use std::io::Write;
        let pane = ExtensionId::parse("app.workspace-findings").unwrap();
        let source = ExtensionId::parse("harness.codex.fixture").unwrap();
        let reference = "opaque-checked-reference";
        let pinned = 72.into();
        let mut workspace = Workspace::new();
        let mut page = empty_history_page();
        page.history_identity = Some("finding-history".into());
        page.snapshot.history_snapshot_id = pinned;
        page.initial_pane = Some(pane.clone());
        page.snapshot.panes.insert(
            pane.clone(),
            agenturm_kernel::PaneModel {
                title: "Findings".into(),
                rows: Vec::new(),
            },
        );
        let occurrence = |id: &str, protected: Option<crate::FindingSource>| {
            let availability = if protected.is_some() {
                crate::FindingAvailability::Available
            } else {
                crate::FindingAvailability::RecordedMetadataOnly
            };
            crate::FindingOccurrence {
                position: ObservationPosition {
                    observed_at_unix_ns: 12,
                    harness_id: source.as_str().into(),
                    event_id: id.into(),
                    revision: 1,
                    snapshot_id: pinned,
                },
                identity: agenturm_kernel::ObservationIdentity::session("fixture-session"),
                evaluation: None,
                source: protected,
                details: Vec::new(),
                related_signals: Vec::new(),
                availability,
            }
        };
        let mut selected = occurrence("selected-check", None);
        let command = occurrence("companion-tool", None).position;
        selected.related_signals = vec![("Tool · shell · failed".into(), command.clone())];
        selected.source = Some(crate::FindingSource::CompanionCommand {
            reference: reference.into(),
            position: command,
        });
        page.features.findings = Some((
            pane,
            crate::FindingsPage {
                groups: vec![crate::FindingGroup {
                    source_id: source.clone(),
                    kind: "Check",
                    severity: "error".into(),
                    signal: "Failed check".into(),
                    occurrences: vec![occurrence("unsupported-sibling", None), selected],
                }],
                snapshot_id: pinned,
                scanned: 2,
                has_older: false,
                evaluation_partial: false,
                retained_mode: agenturm_kernel::retained_history::RetainedFindingMode::Projected,
            },
        ));
        workspace.history.push(HistoryView::new(
            HistorySelection::All(WorkspaceView::Findings),
            page,
        ));
        let (sender, requests) = mpsc::channel();
        let key = |workspace: &mut Workspace, code| {
            assert!(!press(workspace, &sender, code));
        };
        key(&mut workspace, KeyCode::Char('s'));
        key(&mut workspace, KeyCode::Enter);
        key(&mut workspace, KeyCode::Enter);
        key(&mut workspace, KeyCode::Char('s'));
        assert!(requests.try_recv().is_err());
        assert_eq!(
            workspace.message.as_deref(),
            Some("Protected source unavailable for this finding")
        );
        key(&mut workspace, KeyCode::Esc);
        key(&mut workspace, KeyCode::Down);
        key(&mut workspace, KeyCode::Enter);
        let request = |workspace: &mut Workspace| {
            key(workspace, KeyCode::Char('s'));
            let WorkspaceRequest::Work(WorkCommand::RevealInvestigation {
                reference: selected,
                history_identity,
                delivery,
            }) = requests.try_recv().unwrap()
            else {
                panic!("expected gated finding source reveal")
            };
            assert_eq!(selected, reference);
            assert_eq!(history_identity.as_deref(), Some("finding-history"));
            delivery
        };

        let mut cancelled = request(&mut workspace);
        key(&mut workspace, KeyCode::Esc);
        assert_eq!(
            cancelled.flush().unwrap_err().kind(),
            std::io::ErrorKind::BrokenPipe
        );
        workspace.finish(Err("late callback failure".into()));
        assert!(workspace.message.is_none());

        let mut delivery = request(&mut workspace);
        let body = "synthetic-granted-finding-command";
        serde_json::to_writer(&mut delivery, body).unwrap();
        let send = std::thread::spawn(move || delivery.flush());
        let receiver = workspace.prompt_receiver.take().unwrap();
        let bytes = receiver
            .frames
            .recv_timeout(Duration::from_secs(1))
            .unwrap();
        let text: String = serde_json::from_slice(&bytes).unwrap();
        workspace.prompt = Some(PromptScreen::new(text, receiver, Instant::now()));
        key(&mut workspace, KeyCode::Char('c'));
        key(&mut workspace, KeyCode::Char('x'));
        assert!(workspace.view_io.clipboard.is_none());
        assert!(workspace.view_io.form.is_none());
        let mut terminal = Terminal::new(TestBackend::new(60, 18)).unwrap();
        terminal
            .draw(|frame| draw_workspace(frame, &mut workspace))
            .unwrap();
        assert!(terminal.backend().to_string().contains(body));
        key(&mut workspace, KeyCode::Esc);
        assert!(!send.is_finished());
        terminal
            .draw(|frame| draw_workspace(frame, &mut workspace))
            .unwrap();
        let redacted = terminal.backend().to_string();
        assert!(!redacted.contains(body));
        assert!(!redacted.contains(reference));
        assert!(redacted.contains("Exact retained occurrence"));
        assert!(redacted.contains("Available · press s to inspect"));
        assert!(!redacted.contains("selected-check"));
        workspace.acknowledge_redaction();
        assert!(send.join().unwrap().is_ok());
        workspace.finish(Ok(WorkspaceResponse::Work(WorkResult::Status(
            String::new(),
        ))));
        let selected = workspace
            .history
            .last_mut()
            .unwrap()
            .page
            .active_findings()
            .and_then(|browser| browser.inspected_occurrence())
            .unwrap();
        assert_eq!(selected.position.event_id, "selected-check");
        key(&mut workspace, KeyCode::Char('#'));
        terminal
            .draw(|frame| draw_workspace(frame, &mut workspace))
            .unwrap();
        let receipt = terminal.backend().to_string();
        assert!(receipt.contains("selected-check"));
        assert!(receipt.contains("Reveal event  companion-tool"));
        assert!(!receipt.contains(body));
        assert!(!receipt.contains(reference));
        assert!(
            !workspace
                .loaded_view()
                .unwrap()
                .plain_text()
                .unwrap()
                .contains(reference)
        );
    }

    #[test]
    fn selected_log_requires_the_page_history_and_redacts_before_acknowledgement() {
        use std::io::Write;
        let pane = ExtensionId::parse("app.workspace-findings").unwrap();
        let source_id = ExtensionId::parse("otlp.logs").unwrap();
        let event_id = format!("otlp-error-log:{}", "a".repeat(64));
        let snapshot_id = 83.into();
        let row_identity = agenturm_kernel::ObservationIdentity::source();
        let log = crate::TelemetryLogEntry {
            history_identity: "history-identity".into(),
            source_id: source_id.clone(),
            native_source_id: None,
            event_id: event_id.clone(),
            revision: 0,
            observed_at_unix_ns: 0,
            identity: row_identity.clone(),
            snapshot_id,
        };
        let occurrence = |selected: crate::TelemetryLogEntry| crate::FindingOccurrence {
            position: ObservationPosition {
                observed_at_unix_ns: 0,
                harness_id: source_id.as_str().into(),
                event_id: event_id.clone(),
                revision: 0,
                snapshot_id,
            },
            identity: row_identity.clone(),
            evaluation: None,
            details: Vec::new(),
            source: Some(crate::FindingSource::Log(Box::new(selected))),
            related_signals: Vec::new(),
            availability: crate::FindingAvailability::Available,
        };
        let mut wrong_history = log.clone();
        wrong_history.history_identity = "other-history".into();
        let mut wrong_scope = log.clone();
        wrong_scope.identity = agenturm_kernel::ObservationIdentity::session("unrelated");
        let mut page = empty_history_page();
        page.history_identity = Some(log.history_identity.clone());
        page.snapshot.history_snapshot_id = snapshot_id;
        page.initial_pane = Some(pane.clone());
        page.snapshot.panes.insert(
            pane.clone(),
            agenturm_kernel::PaneModel {
                title: "Findings".into(),
                rows: Vec::new(),
            },
        );
        page.features.findings = Some((
            pane,
            crate::FindingsPage {
                groups: vec![crate::FindingGroup {
                    source_id: source_id.clone(),
                    kind: "Error log",
                    severity: "error".into(),
                    signal: "Recorded error log".into(),
                    occurrences: vec![
                        occurrence(wrong_history),
                        occurrence(wrong_scope),
                        occurrence(log.clone()),
                    ],
                }],
                snapshot_id,
                scanned: 3,
                has_older: false,
                evaluation_partial: false,
                retained_mode: agenturm_kernel::retained_history::RetainedFindingMode::Projected,
            },
        ));
        let mut workspace = Workspace::new();
        workspace.history.push(HistoryView::new(
            HistorySelection::All(WorkspaceView::Findings),
            page,
        ));
        let (sender, requests) = mpsc::channel();
        let key = |workspace: &mut Workspace, code| assert!(!press(workspace, &sender, code));
        key(&mut workspace, KeyCode::Enter);
        for _ in 0..2 {
            key(&mut workspace, KeyCode::Enter);
            key(&mut workspace, KeyCode::Char('s'));
            assert!(requests.try_recv().is_err());
            key(&mut workspace, KeyCode::Esc);
            key(&mut workspace, KeyCode::Down);
        }
        key(&mut workspace, KeyCode::Enter);
        key(&mut workspace, KeyCode::Char('s'));
        let WorkspaceRequest::Work(WorkCommand::RevealTelemetryLog(selected, mut delivery)) =
            requests.try_recv().unwrap()
        else {
            panic!("expected exact log source request");
        };
        assert_eq!(*selected, log);
        let body = "synthetic private log text";
        serde_json::to_writer(&mut delivery, body).unwrap();
        let send = std::thread::spawn(move || delivery.flush());
        let receiver = workspace.prompt_receiver.take().unwrap();
        let bytes = receiver
            .frames
            .recv_timeout(Duration::from_secs(1))
            .unwrap();
        workspace.prompt = Some(PromptScreen::new(
            serde_json::from_slice::<String>(&bytes).unwrap(),
            receiver,
            Instant::now(),
        ));
        for code in [KeyCode::Char('c'), KeyCode::Char('x')] {
            key(&mut workspace, code);
        }
        assert!(workspace.view_io.clipboard.is_none());
        assert!(workspace.view_io.form.is_none());
        let mut terminal = Terminal::new(TestBackend::new(60, 18)).unwrap();
        terminal
            .draw(|frame| draw_workspace(frame, &mut workspace))
            .unwrap();
        assert!(terminal.backend().to_string().contains(body));
        key(&mut workspace, KeyCode::Esc);
        assert!(!send.is_finished());
        terminal
            .draw(|frame| draw_workspace(frame, &mut workspace))
            .unwrap();
        let redacted = terminal.backend().to_string();
        assert!(!redacted.contains(body));
        assert!(redacted.contains("Recorded error log"));
        workspace.acknowledge_redaction();
        assert!(send.join().unwrap().is_ok());
        assert!(
            !workspace
                .loaded_view()
                .unwrap()
                .plain_text()
                .unwrap()
                .contains(body)
        );
    }

    #[test]
    fn investigation_keeps_exact_turn_scope_and_returns_to_the_same_inspector() {
        let mut workspace = Workspace::new();
        let mut session = session("harness.pi", "retained-session", "completed", None);
        session.history_identity = Some("catalog-history".into());
        let turn = RecordedTurn {
            harness_id: session.harness_id.clone(),
            session_id: session.session_id.clone(),
            turn_id: "chosen-turn".into(),
            worker_id: Some("worker-1".into()),
            snapshot_id: 17.into(),
            observed_at_unix_ns: 0,
            lifecycle: None,
        };
        workspace.agents.update(catalog(vec![session.clone()]));
        workspace.history.push(HistoryView::new(
            HistorySelection::Session(session.clone(), SessionView::Overview),
            empty_history_page(),
        ));
        let mut page = empty_history_page();
        page.snapshot.history_snapshot_id = turn.snapshot_id;
        page.history_identity = Some("inspector-history".into());
        workspace
            .history
            .push(HistoryView::new(HistorySelection::Turn(turn.clone()), page));
        let (sender, requests) = mpsc::channel();
        let ctrl_f = event::KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL);
        assert!(!workspace.key(&sender, ctrl_f));
        assert!(!press(&mut workspace, &sender, KeyCode::Tab));
        for ch in ['q', 'x', '1'] {
            assert!(!press(&mut workspace, &sender, KeyCode::Char(ch)));
        }
        assert!(!press(&mut workspace, &sender, KeyCode::Enter));
        let WorkspaceRequest::Work(WorkCommand::Investigate(read)) = requests.try_recv().unwrap()
        else {
            panic!("expected an investigation request");
        };
        assert_eq!(read.kind, InvestigationKind::Instruction);
        assert_eq!(read.query, "qx1");
        assert_eq!(read.history_identity.as_deref(), Some("inspector-history"));
        assert_eq!(read.snapshot_id, Some(turn.snapshot_id));
        assert_eq!(
            read.owner,
            Some(WorkAnchor {
                source: turn.harness_id.clone(),
                session: turn.session_id.clone(),
                worker: turn.worker_id.clone(),
                turn: Some(turn.turn_id.clone()),
            })
        );
        workspace.finish(Ok(WorkspaceResponse::Work(WorkResult::Investigation(
            Box::new(InvestigationPage {
                history_identity: Some("inspector-history".into()),
                rows: vec![InvestigationMatch {
                    position: ObservationPosition {
                        observed_at_unix_ns: 10,
                        harness_id: turn.harness_id.clone(),
                        event_id: "exact-event".into(),
                        revision: 3,
                        snapshot_id: turn.snapshot_id,
                    },
                    session: Some(turn.session_id.clone()),
                    turn: Some(turn.turn_id.clone()),
                    worker: turn.worker_id.clone(),
                    operation: None,
                    label: "Verified instruction match",
                    action: None,
                    source_reference: Some("opaque-reference".into()),
                }],
                snapshot_id: turn.snapshot_id,
                inspected: 3,
                verified: Some(2),
                unavailable: 1,
                next_cursor: Some("older-page".into()),
                failure_mode: None,
                failure_incidents: Vec::new(),
            }),
        ))));
        for (width, height) in [(120, 32), (60, 18)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| draw_workspace(frame, &mut workspace))
                .unwrap();
            let screen = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            for label in [
                "Investigate retained history",
                "Exact turn",
                "Verified instruction match",
                "2 verified / 1 unavailable",
                "PgDn more",
                "Enter open source",
            ] {
                assert!(
                    screen.contains(label),
                    "missing {label} at {width}×{height}"
                );
            }
            assert!(!screen.contains("opaque-reference"));
        }
        assert!(!press(&mut workspace, &sender, KeyCode::Enter));
        let WorkspaceRequest::Work(WorkCommand::RevealInvestigation {
            reference,
            history_identity,
            ..
        }) = requests.try_recv().unwrap()
        else {
            panic!("expected an exact protected reveal request");
        };
        assert_eq!(reference, "opaque-reference");
        assert_eq!(history_identity.as_deref(), Some("inspector-history"));
        workspace.finish(Ok(WorkspaceResponse::Work(WorkResult::Status(
            String::new(),
        ))));
        assert!(!press(&mut workspace, &sender, KeyCode::PageDown));
        let WorkspaceRequest::Work(WorkCommand::Investigate(read)) = requests.try_recv().unwrap()
        else {
            panic!("expected a continuation request");
        };
        assert_eq!(read.cursor.as_deref(), Some("older-page"));
        assert_eq!(read.history_identity.as_deref(), Some("inspector-history"));
        assert_eq!(read.snapshot_id, Some(turn.snapshot_id));
        assert!(!press(&mut workspace, &sender, KeyCode::Esc));
        workspace.finish(Err("late reply after back".into()));
        assert!(workspace.message.is_none());
        assert_eq!(workspace.history.len(), 2);
        assert!(
            matches!(&workspace.history.last().unwrap().selection, HistorySelection::Turn(row) if row == &turn)
        );
        assert_eq!(workspace.agents.current(), Some(&session));

        workspace.history.clear();
        assert!(!workspace.key(&sender, ctrl_f));
        assert!(!press(&mut workspace, &sender, KeyCode::Tab));
        for ch in ['c', 'x', 'q'] {
            assert!(!press(&mut workspace, &sender, KeyCode::Char(ch)));
        }
        assert!(workspace.view_io.clipboard.is_none());
        assert!(workspace.view_io.form.is_none());
        assert!(!press(&mut workspace, &sender, KeyCode::Enter));
        let WorkspaceRequest::Work(WorkCommand::Investigate(read)) = requests.try_recv().unwrap()
        else {
            panic!("expected an investigation request from the roster");
        };
        assert_eq!(read.query, "cxq");
        assert_eq!(read.history_identity.as_deref(), Some("catalog-history"));
    }

    #[test]
    fn selected_run_failure_shortcut_forwards_catalog_file_binding() {
        let binding = LocalHistoryFile {
            identity: [3; 32],
            version: [7; 32],
        };
        let mut row = session("harness.pi", "selected", "failed", None);
        row.history_identity = Some("selected-history".into());
        let mut page = catalog(vec![row]);
        page.local_history_file = Some(binding);
        let mut workspace = Workspace::new();
        workspace.agents.update(page);
        let (sender, requests) = mpsc::channel();
        press(
            &mut workspace,
            &sender,
            KeyCode::Char(keymap::RECORDED_FAILURES_KEY),
        );
        let WorkspaceRequest::Work(WorkCommand::Investigate(read)) = requests.try_recv().unwrap()
        else {
            panic!("expected selected-run failure investigation");
        };
        assert_eq!(read.kind, InvestigationKind::Failures);
        assert_eq!(
            read.selected_history
                .as_ref()
                .and_then(|selection| selection.local_file),
            Some(binding)
        );
    }

    #[test]
    fn preselected_worker_turn_failure_search_cannot_widen() {
        let mut workspace = Workspace::new();
        let (sender, requests) = mpsc::channel();
        for worker in ["worker-amber", "worker-blue"] {
            let turn = RecordedTurn {
                harness_id: "harness.fixture".into(),
                session_id: "shared-session".into(),
                turn_id: "reused-turn".into(),
                worker_id: Some(worker.into()),
                snapshot_id: 17.into(),
                observed_at_unix_ns: 0,
                lifecycle: None,
            };
            let mut page = empty_history_page();
            page.history_identity = Some("selected-history".into());
            page.snapshot.history_snapshot_id = turn.snapshot_id;
            workspace
                .history
                .push(HistoryView::new(HistorySelection::Turn(turn.clone()), page));

            for from_palette in [false, true] {
                if from_palette {
                    press(&mut workspace, &sender, KeyCode::Char(':'));
                    for ch in "Investigate failures".chars() {
                        press(&mut workspace, &sender, KeyCode::Char(ch));
                    }
                    press(&mut workspace, &sender, KeyCode::Enter);
                } else {
                    workspace.key(
                        &sender,
                        event::KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL),
                    );
                }
                press(&mut workspace, &sender, KeyCode::Char('s'));
                let screen = workspace_text(&mut workspace, 80, 24);
                assert!(screen.contains("Recorded failures"), "{screen}");
                assert!(!screen.contains("s scope"), "{screen}");
                assert!(!screen.contains("All authorized sources"), "{screen}");
                press(&mut workspace, &sender, KeyCode::Enter);
                let WorkspaceRequest::Work(WorkCommand::Investigate(read)) =
                    requests.try_recv().unwrap()
                else {
                    panic!("expected a failure search for the already selected turn");
                };
                assert_eq!(read.kind, InvestigationKind::Failures);
                assert_eq!(read.snapshot_id, Some(turn.snapshot_id));
                assert_eq!(read.history_identity.as_deref(), Some("selected-history"));
                assert_eq!(
                    read.owner,
                    Some(WorkAnchor {
                        source: turn.harness_id.clone(),
                        session: turn.session_id.clone(),
                        turn: Some(turn.turn_id.clone()),
                        worker: turn.worker_id.clone(),
                    })
                );
                press(&mut workspace, &sender, KeyCode::Esc);
                workspace.finish(Err("late search reply".into()));
                assert!(matches!(
                    workspace.history.last().map(|view| &view.selection),
                    Some(HistorySelection::Turn(row)) if row == &turn
                ));
            }
            workspace.history.pop();
        }
    }

    #[test]
    fn worker_recorded_failures_require_an_exact_turn() {
        let mut workspace = Workspace::new();
        let mut row = session("harness.pi.workers", "session", "failed", None);
        row.worker_id = Some("selected-worker".into());
        row.turn_id = Some("last-lifecycle-turn".into());
        row.snapshot_id = 17.into();
        row.history_identity = Some("worker-history".into());
        let mut other = session("harness.pi.workers", "other-session", "failed", None);
        other.updated_at_unix_ns = row.updated_at_unix_ns.saturating_sub(1);
        let binding = LocalHistoryFile {
            identity: [5; 32],
            version: [8; 32],
        };
        let mut page = catalog(vec![row.clone(), other]);
        page.local_history_file = Some(binding);
        workspace.agents.update(page);
        workspace.agents.filter = Filter::Attention;
        workspace.agents.time_scope = TimeScope::History;
        workspace.agents.failed_runs_only = true;
        workspace.agents.session_scope = Some(session_key(&row));
        workspace.agents.search = "session".into();
        workspace.agents.apply_filters(Some(&session_key(&row)));
        workspace.agents.display_offset = 1;
        workspace.agents.wheel_scrolling = true;
        assert_eq!(workspace.agents.current(), Some(&row));
        let (sender, requests) = mpsc::channel();
        let turn = RecordedTurn {
            harness_id: row.harness_id.clone(),
            session_id: row.session_id.clone(),
            worker_id: row.worker_id.clone(),
            turn_id: "reused-turn".into(),
            snapshot_id: row.snapshot_id,
            observed_at_unix_ns: 0,
            lifecycle: None,
        };
        let mut sibling = turn.clone();
        sibling.worker_id = Some("sibling-worker".into());
        let mut stale = turn.clone();
        stale.turn_id = "stale-turn".into();
        stale.snapshot_id = 1.into();
        let older = ObservationPosition {
            observed_at_unix_ns: 1,
            harness_id: row.harness_id.clone(),
            event_id: "oldest-worker-row".into(),
            revision: 0,
            snapshot_id: row.snapshot_id,
        };

        for action in [
            keymap::id::RECORDED_FAILURES,
            keymap::id::HISTORY_FAILURES,
            keymap::id::HISTORY_INSTRUCTIONS,
        ] {
            workspace.run_action(&sender, action);
            let WorkspaceRequest::Work(WorkCommand::InvestigationTurns {
                owner,
                snapshot_id,
                history_identity,
                selected_history,
                before,
            }) = requests.try_recv().unwrap()
            else {
                panic!("expected turn chooser read");
            };
            assert_eq!(owner, WorkAnchor::from(&row));
            assert_eq!(snapshot_id, row.snapshot_id);
            assert_eq!(history_identity, row.history_identity);
            assert_eq!(before, None);
            if action == keymap::id::RECORDED_FAILURES {
                assert_eq!(
                    selected_history.and_then(|selected| selected.local_file),
                    Some(binding)
                );
            } else {
                assert!(selected_history.is_none());
            }
            workspace.finish(Ok(WorkspaceResponse::Work(
                WorkResult::InvestigationTurns {
                    turns: vec![sibling.clone(), stale.clone(), turn.clone()],
                    has_more: true,
                    next_before: Some(older.clone()),
                },
            )));
            for (width, height) in [(60, 18), (80, 24)] {
                let screen = workspace_text(&mut workspace, width, height);
                for label in [
                    "Choose a recorded turn",
                    "Worker: selected-worker",
                    "Enter choose turn",
                    "Only recent worker evidence",
                    "reused-turn",
                ] {
                    assert!(
                        screen.contains(label),
                        "{width}×{height}: {label}\n{screen}"
                    );
                }
                for wrong in ["sibling-worker", "stale-turn", "last-lifecycle-turn"] {
                    assert!(!screen.contains(wrong), "{screen}");
                }
            }
            press(&mut workspace, &sender, KeyCode::Char('s'));
            press(&mut workspace, &sender, KeyCode::Enter);
            let (kind, query) = if action == keymap::id::HISTORY_INSTRUCTIONS {
                assert!(requests.try_recv().is_err(), "private query needs text");
                for ch in "fixture".chars() {
                    press(&mut workspace, &sender, KeyCode::Char(ch));
                }
                press(&mut workspace, &sender, KeyCode::Enter);
                (InvestigationKind::Instruction, "fixture")
            } else {
                (InvestigationKind::Failures, "")
            };
            let WorkspaceRequest::Work(WorkCommand::Investigate(read)) =
                requests.try_recv().unwrap()
            else {
                panic!("expected an exact worker-turn investigation");
            };
            assert_eq!(read.kind, kind);
            assert_eq!(read.query, query);
            assert_eq!(read.snapshot_id, Some(row.snapshot_id));
            assert_eq!(read.history_identity, row.history_identity);
            assert_eq!(
                read.owner,
                Some(WorkAnchor {
                    turn: Some(turn.turn_id.clone()),
                    ..WorkAnchor::from(&row)
                })
            );
            if action == keymap::id::RECORDED_FAILURES {
                assert_eq!(
                    read.selected_history
                        .as_ref()
                        .and_then(|selected| selected.local_file),
                    Some(binding)
                );
            } else {
                assert!(read.selected_history.is_none());
            }
            press(&mut workspace, &sender, KeyCode::Esc);
            workspace.finish(Err("late investigation result".into()));
            assert!(workspace.message.is_none());
            assert_eq!(workspace.agents.current(), Some(&row));
            assert_eq!(workspace.agents.search, "session");
            assert_eq!(workspace.agents.filter, Filter::Attention);
            assert_eq!(workspace.agents.time_scope, TimeScope::History);
            assert!(workspace.agents.failed_runs_only);
            assert_eq!(workspace.agents.session_scope, Some(session_key(&row)));
            assert_eq!(workspace.agents.display_offset, 1);
            assert!(workspace.agents.wheel_scrolling);
        }

        press(
            &mut workspace,
            &sender,
            KeyCode::Char(keymap::RECORDED_FAILURES_KEY),
        );
        let WorkspaceRequest::Work(WorkCommand::InvestigationTurns {
            selected_history,
            before,
            ..
        }) = requests.try_recv().unwrap()
        else {
            panic!("expected worker turn chooser request");
        };
        assert_eq!(before, None);
        assert_eq!(
            selected_history.and_then(|selected| selected.local_file),
            Some(binding)
        );
        workspace.finish(Ok(WorkspaceResponse::Work(
            WorkResult::InvestigationTurns {
                turns: vec![],
                has_more: false,
                next_before: None,
            },
        )));
        let screen = workspace_text(&mut workspace, 60, 18);
        assert!(screen.contains("No recorded turns in this worker's evidence page"));
        assert!(screen.contains("Worker records without a turn"));
        for key in [KeyCode::Down, KeyCode::Enter, KeyCode::Char('s')] {
            press(&mut workspace, &sender, key);
        }
        assert!(requests.try_recv().is_err());
        press(&mut workspace, &sender, KeyCode::Esc);
        assert_eq!(workspace.agents.current(), Some(&row));
        assert_eq!(workspace.agents.search, "session");
        assert_eq!(workspace.agents.filter, Filter::Attention);
        assert_eq!(workspace.agents.time_scope, TimeScope::History);
        assert!(workspace.agents.failed_runs_only);
        assert_eq!(workspace.agents.session_scope, Some(session_key(&row)));
        assert_eq!(workspace.agents.display_offset, 1);
        assert!(workspace.agents.wheel_scrolling);
    }

    #[test]
    fn worker_turn_chooser_continuation_preserves_exact_binding() {
        let mut workspace = Workspace::new();
        let mut row = session("harness.pi.workers", "session", "failed", None);
        row.worker_id = Some("selected-worker".into());
        row.snapshot_id = 17.into();
        row.history_identity = Some("worker-history".into());
        let binding = LocalHistoryFile {
            identity: [2; 32],
            version: [6; 32],
        };
        let mut page = catalog(vec![row.clone()]);
        page.local_history_file = Some(binding);
        workspace.agents.update(page);
        let (sender, requests) = mpsc::channel();
        let turn = |id: &str| RecordedTurn {
            harness_id: row.harness_id.clone(),
            session_id: row.session_id.clone(),
            worker_id: row.worker_id.clone(),
            turn_id: id.into(),
            snapshot_id: row.snapshot_id,
            observed_at_unix_ns: 0,
            lifecycle: None,
        };
        let older = ObservationPosition {
            observed_at_unix_ns: 1,
            harness_id: row.harness_id.clone(),
            event_id: "oldest-worker-row".into(),
            revision: 0,
            snapshot_id: row.snapshot_id,
        };
        workspace.run_action(&sender, keymap::id::RECORDED_FAILURES);
        let WorkspaceRequest::Work(WorkCommand::InvestigationTurns {
            owner,
            snapshot_id,
            history_identity,
            selected_history,
            before,
        }) = requests.try_recv().unwrap()
        else {
            panic!("expected initial worker turn request");
        };
        assert_eq!(owner, WorkAnchor::from(&row));
        assert_eq!(snapshot_id, row.snapshot_id);
        assert_eq!(history_identity, row.history_identity);
        assert_eq!(before, None);
        assert_eq!(
            selected_history.and_then(|selected| selected.local_file),
            Some(binding)
        );
        workspace.finish(Ok(WorkspaceResponse::Work(
            WorkResult::InvestigationTurns {
                turns: vec![turn("newest-turn")],
                has_more: true,
                next_before: Some(older.clone()),
            },
        )));
        let screen = workspace_text(&mut workspace, 80, 24);
        assert!(screen.contains("newest-turn"), "{screen}");
        assert!(screen.contains("PgDn older turns"), "{screen}");
        assert!(screen.contains("Only recent worker evidence"), "{screen}");
        press(&mut workspace, &sender, KeyCode::PageDown);
        let WorkspaceRequest::Work(WorkCommand::InvestigationTurns {
            owner,
            snapshot_id,
            history_identity,
            selected_history,
            before,
        }) = requests.try_recv().unwrap()
        else {
            panic!("expected older worker turn request");
        };
        assert_eq!(owner, WorkAnchor::from(&row));
        assert_eq!(snapshot_id, row.snapshot_id);
        assert_eq!(history_identity, row.history_identity);
        assert_eq!(before, Some(older));
        assert_eq!(
            selected_history.and_then(|selected| selected.local_file),
            Some(binding)
        );
        workspace.finish(Ok(WorkspaceResponse::Work(
            WorkResult::InvestigationTurns {
                turns: vec![turn("newest-turn"), turn("older-turn")],
                has_more: false,
                next_before: None,
            },
        )));
        let screen = workspace_text(&mut workspace, 80, 24);
        assert!(
            screen.contains("newest-turn") && screen.contains("older-turn"),
            "{screen}"
        );
        assert!(!screen.contains("PgDn older turns"), "{screen}");
        assert!(
            screen.contains("Worker records without a turn are outside this search."),
            "{screen}"
        );
        press(&mut workspace, &sender, KeyCode::PageDown);
        assert!(requests.try_recv().is_err());
        press(&mut workspace, &sender, KeyCode::Down);
        press(&mut workspace, &sender, KeyCode::Enter);
        let WorkspaceRequest::Work(WorkCommand::Investigate(read)) = requests.try_recv().unwrap()
        else {
            panic!("expected exact turn investigation");
        };
        assert_eq!(
            read.owner.as_ref().and_then(|owner| owner.turn.as_deref()),
            Some("older-turn")
        );
        assert_eq!(
            read.selected_history
                .as_ref()
                .and_then(|selected| selected.local_file),
            Some(binding)
        );
    }

    #[test]
    fn worker_turn_reader_limitation_fails_closed_in_chooser() {
        let mut workspace = Workspace::new();
        let mut row = session("harness.pi.workers", "session", "failed", None);
        row.worker_id = Some("selected-worker".into());
        row.snapshot_id = 17.into();
        row.history_identity = Some("worker-history".into());
        workspace.agents.update(catalog(vec![row.clone()]));
        let (sender, requests) = mpsc::channel();
        workspace.run_action(&sender, keymap::id::RECORDED_FAILURES);
        assert!(matches!(
            requests.try_recv(),
            Ok(WorkspaceRequest::Work(WorkCommand::InvestigationTurns {
                owner,
                snapshot_id,
                history_identity,
                before: None,
                ..
            })) if owner.worker.as_deref() == Some("selected-worker")
                && snapshot_id == row.snapshot_id
                && history_identity == row.history_identity
        ));
        workspace.finish(Err(
            "Could not read exact worker turns: observation store does not support exact worker history queries"
                .into(),
        ));
        let screen = workspace_text(&mut workspace, 120, 30);
        let compact: String = screen.split_whitespace().collect();
        for label in [
            "Choose a recorded turn",
            "Worker: selected-worker",
            "Recorded turns could not be loaded for this worker.",
            "Could not read exact worker turns",
            "observation store does not support exact worker history queries",
        ] {
            assert!(
                compact.contains(&label.replace(' ', "")),
                "missing {label}:\n{screen}"
            );
        }
        assert!(!screen.contains("All authorized sources"));
        assert!(!screen.contains("Investigate retained history"));
        assert!(!screen.contains("s scope"));
        for key in [KeyCode::Down, KeyCode::Enter, KeyCode::Char('s')] {
            press(&mut workspace, &sender, key);
        }
        assert!(requests.try_recv().is_err());
        press(&mut workspace, &sender, KeyCode::Esc);
        assert_eq!(workspace.agents.current(), Some(&row));
        assert!(workspace.investigation.is_none());
    }

    #[test]
    fn closing_worker_turn_chooser_discards_its_late_reply() {
        let mut workspace = Workspace::new();
        let mut row = session("harness.pi.workers", "session", "failed", None);
        row.worker_id = Some("selected-worker".into());
        workspace.agents.update(catalog(vec![row.clone()]));
        let (sender, requests) = mpsc::channel();
        workspace.run_action(&sender, keymap::id::RECORDED_FAILURES);
        assert!(matches!(
            requests.try_recv(),
            Ok(WorkspaceRequest::Work(
                WorkCommand::InvestigationTurns { .. }
            ))
        ));
        press(&mut workspace, &sender, KeyCode::Esc);
        workspace.run_action(&sender, keymap::id::RECORDED_FAILURES);
        assert!(requests.try_recv().is_err(), "wait for the ordered reader");
        workspace.finish(Ok(WorkspaceResponse::Work(
            WorkResult::InvestigationTurns {
                turns: vec![RecordedTurn {
                    harness_id: row.harness_id,
                    session_id: row.session_id,
                    worker_id: row.worker_id,
                    turn_id: "closed-chooser-turn".into(),
                    snapshot_id: row.snapshot_id,
                    observed_at_unix_ns: 0,
                    lifecycle: None,
                }],
                has_more: false,
                next_before: None,
            },
        )));
        let (request, change) = workspace.deferred_request.take().unwrap();
        workspace.request(&sender, request, change);
        assert!(matches!(
            requests.try_recv(),
            Ok(WorkspaceRequest::Work(
                WorkCommand::InvestigationTurns { .. }
            ))
        ));
        workspace.finish(Ok(WorkspaceResponse::Work(
            WorkResult::InvestigationTurns {
                turns: vec![],
                has_more: false,
                next_before: None,
            },
        )));
        let screen = workspace_text(&mut workspace, 60, 18);
        assert!(!screen.contains("closed-chooser-turn"));
        press(&mut workspace, &sender, KeyCode::Enter);
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn numeric_shortcuts_route_recorded_views_and_return_to_the_same_agent() {
        let mut workspace = Workspace::new();
        let selected = session("harness.pi", "selected", "completed", None);
        let mut other = session("harness.codex", "other", "running", None);
        other.updated_at_unix_ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64;
        workspace
            .agents
            .update(catalog(vec![other, selected.clone()]));
        let (sender, requests) = mpsc::channel();
        assert!(!press(&mut workspace, &sender, KeyCode::Down));
        for (key, expected) in [
            ('2', WorkspaceView::Activity),
            ('3', WorkspaceView::Mcp),
            ('4', WorkspaceView::Traces),
            ('6', WorkspaceView::Metrics),
            ('7', WorkspaceView::Findings),
            ('9', WorkspaceView::Operations),
        ] {
            assert!(!press(&mut workspace, &sender, KeyCode::Char(key)));
            let WorkspaceRequest::History {
                selection: HistorySelection::All(view),
                before: None,
                ..
            } = requests.try_recv().unwrap()
            else {
                panic!("missing workspace destination")
            };
            assert_eq!(view, expected);
            workspace.finish(Ok(WorkspaceResponse::History(empty_history_page())));
            assert_eq!(
                workspace.history.len(),
                1,
                "tab changes replace the current global view"
            );
            if key == '6' {
                assert_eq!(
                    workspace.history[0].page.ui.selected_title(),
                    Some("Metrics")
                );
            }
        }
        assert!(!press(&mut workspace, &sender, KeyCode::Char('5')));
        assert!(matches!(
            requests.try_recv(),
            Ok(WorkspaceRequest::Work(WorkCommand::HostHistory(None)))
        ));
        workspace.pending = None;
        assert!(!press(&mut workspace, &sender, KeyCode::Char('1')));
        assert!(workspace.history.is_empty());
        assert_eq!(workspace.agents.current(), Some(&selected));
    }

    #[test]
    fn text_focus_and_local_prompt_precede_global_shortcuts() {
        let mut workspace = Workspace::new();
        workspace.agents.update(catalog(vec![session(
            "harness.codex",
            "selected",
            "completed",
            None,
        )]));
        let (sender, requests) = mpsc::channel();
        let review = event::KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert!(!press(&mut workspace, &sender, KeyCode::Char('/')));
        for c in ['4', 'p', 'm', 'q'] {
            assert!(!press(&mut workspace, &sender, KeyCode::Char(c)));
        }
        assert!(!workspace.key(&sender, review));
        assert!(!press(&mut workspace, &sender, KeyCode::F(1)));
        assert!(!press(&mut workspace, &sender, KeyCode::Char('9')));
        assert!(!press(&mut workspace, &sender, KeyCode::Esc));
        assert!(workspace.agents.editing);
        assert_eq!(workspace.agents.search, "4pmq");
        assert!(!workspace.agents.paused);
        assert!(requests.try_recv().is_err());
        assert!(!press(&mut workspace, &sender, KeyCode::Esc));
        assert!(!press(&mut workspace, &sender, KeyCode::Char('a')));

        let (_delivery, receiver) = prompt_channel(PromptKind::User);
        workspace.prompt = Some(PromptScreen::new(
            "private".into(),
            receiver,
            Instant::now(),
        ));
        for code in [KeyCode::Char('4'), KeyCode::Char('p'), KeyCode::F(1)] {
            assert!(!press(&mut workspace, &sender, code));
        }
        assert!(!workspace.key(&sender, review));
        assert!(workspace.prompt.is_some());
        assert!(!workspace.agents.help && !workspace.agents.paused);
        assert!(requests.try_recv().is_err());
        assert!(!press(&mut workspace, &sender, KeyCode::Esc));
        assert!(workspace.prompt.is_none() && workspace.redact_then_acknowledge.is_none());
        assert!(!workspace.key(&sender, review));
        assert!(
            matches!(requests.try_recv(), Ok(WorkspaceRequest::History { selection: HistorySelection::Session(row, SessionView::Review), before: None, .. }) if row.session_id == "selected")
        );
    }

    #[test]
    fn local_prompt_stays_open_until_closed_without_display_acknowledgement() {
        let now = Instant::now();
        let mut workspace = Workspace::new();
        let (_producer, frames) = mpsc::channel();
        let (acknowledgement, original_ack) = mpsc::channel();
        let active = Arc::new(Mutex::new(true));
        let receiver = PromptReceiver {
            frames,
            acknowledgement,
            active: Arc::clone(&active),
            guarded_active: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            kind: PromptKind::User,
        };
        let (sender, requests) = mpsc::channel();
        workspace.prompt = Some(PromptScreen::new("LOCAL_PROMPT_TEXT".into(), receiver, now));

        let mut terminal = Terminal::new(TestBackend::new(60, 18)).unwrap();
        let mut draw = |workspace: &mut Workspace| {
            terminal
                .draw(|frame| draw_workspace(frame, workspace))
                .unwrap();
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>()
        };
        let rendered = draw(&mut workspace);
        assert!(rendered.contains("LOCAL_PROMPT_TEXT"));
        assert!(rendered.contains("local source"));
        assert!(!rendered.contains("closes after 25s"));
        assert!(!workspace.expire_prompt(now + Duration::from_secs(25)));
        assert!(draw(&mut workspace).contains("LOCAL_PROMPT_TEXT"));
        let prompt = workspace.prompt.as_ref().unwrap();
        assert!(Arc::ptr_eq(&prompt.active, &active));
        assert!(prompt.acknowledge.is_none());
        assert!(original_ack.try_recv().is_err());
        assert!(requests.try_recv().is_err());
        assert!(workspace.view_io.clipboard.is_none());
        assert!(workspace.view_io.form.is_none());

        assert!(!press(&mut workspace, &sender, KeyCode::Esc));
        assert!(workspace.prompt.is_none());
        assert!(!draw(&mut workspace).contains("LOCAL_PROMPT_TEXT"));
        assert!(original_ack.try_recv().is_err());
    }

    #[test]
    fn pause_refresh_and_exact_session_inspector_modes() {
        let mut workspace = Workspace::new();
        let selected = session("harness.pi", "selected", "completed", None);
        workspace.agents.update(catalog(vec![selected]));
        let (sender, requests) = mpsc::channel();
        assert!(!press(&mut workspace, &sender, KeyCode::Char('p')));
        assert!(workspace.agents.paused && requests.try_recv().is_err());
        assert!(!press(&mut workspace, &sender, KeyCode::Char('R')));
        assert!(matches!(
            requests.try_recv(),
            Ok(WorkspaceRequest::Sessions(None))
        ));
        workspace.pending = None;
        assert!(!press(&mut workspace, &sender, KeyCode::Char('p')));
        assert!(!workspace.agents.paused);
        assert!(!press(&mut workspace, &sender, KeyCode::Char('m')));
        assert!(matches!(
            requests.try_recv(),
            Ok(WorkspaceRequest::History {
                selection: HistorySelection::Session(_, SessionView::Overview),
                ..
            })
        ));
        workspace.finish(Ok(WorkspaceResponse::History(empty_history_page())));
        // Choosing Prompts starts its read without an extra Enter.
        assert_eq!(workspace.inspector_tab(), inspector::Tab::Overview);
        assert!(!press(&mut workspace, &sender, KeyCode::Char('m')));
        assert_eq!(workspace.inspector_tab(), inspector::Tab::Prompts);
        assert_eq!(workspace.focus(), keymap::Focus::PromptNavigator);
        assert!(
            matches!(requests.try_recv(), Ok(WorkspaceRequest::Work(WorkCommand::Prompts(owner))) if owner.source == "harness.pi" && owner.session == "selected")
        );
        workspace.finish(Ok(WorkspaceResponse::Work(WorkResult::Prompts(Vec::new()))));
        assert!(workspace.prompt_nav.is_some());
        assert!(workspace.work.is_none());
        // The prompt list is a section and Tab advances to Changes without Back.
        assert!(!press(&mut workspace, &sender, KeyCode::Tab));
        assert!(workspace.prompt_nav.is_none());
        assert!(
            matches!(requests.try_recv(), Ok(WorkspaceRequest::History { selection: HistorySelection::Session(row, SessionView::Changes), .. }) if row.session_id == "selected")
        );
        assert_eq!(workspace.inspector_tab(), inspector::Tab::Changes);
        workspace.finish(Ok(WorkspaceResponse::History(empty_history_page())));
        assert_eq!(workspace.history.len(), 1);
        for mode in [
            SessionView::Activity,
            SessionView::Usage,
            SessionView::Overview,
        ] {
            assert!(!press(&mut workspace, &sender, KeyCode::Char('m')));
            assert!(matches!(requests.try_recv(), Ok(WorkspaceRequest::History {
                selection: HistorySelection::Session(row, selected), ..
            }) if row.session_id == "selected" && selected == mode));
            workspace.finish(Ok(WorkspaceResponse::History(empty_history_page())));
        }
    }

    #[test]
    fn inspector_switches_shared_panes_without_a_loader_round_trip() {
        let row = session("harness.codex", "selected", "completed", None);
        let mut workspace = Workspace::new();
        let mut page = session_history_page(&[]);
        let mut shared = Vec::new();
        for (mode, id, title) in [
            (
                SessionView::Overview,
                "app.session-overview",
                "Session overview",
            ),
            (SessionView::Changes, "app.session-changes", "Changes"),
            (SessionView::Activity, "app.session-activity", "Activity"),
        ] {
            let id = agenturm_kernel::ExtensionId::parse(id).unwrap();
            shared.push((mode, id.clone()));
            page.snapshot.panes.insert(
                id,
                agenturm_kernel::PaneModel {
                    title: title.into(),
                    rows: vec![],
                },
            );
        }
        page.features.inspector_panes = shared.into_boxed_slice();
        workspace.history.push(HistoryView::new(
            HistorySelection::Session(row.clone(), SessionView::Overview),
            page,
        ));
        let (sender, requests) = mpsc::channel();
        for tab in [
            inspector::Tab::Prompts,
            inspector::Tab::Changes,
            inspector::Tab::Activity,
        ] {
            press(&mut workspace, &sender, KeyCode::Tab);
            assert_eq!(workspace.inspector_tab(), tab);
            if tab == inspector::Tab::Prompts {
                assert!(matches!(
                    requests.try_recv(),
                    Ok(WorkspaceRequest::Work(WorkCommand::Prompts(_)))
                ));
                workspace.finish(Ok(WorkspaceResponse::Work(WorkResult::PromptHistory(
                    prompt_page(WorkAnchor::from(&row)),
                ))));
            } else {
                assert!(requests.try_recv().is_err());
            }
            if let Some(mode) = tab.view() {
                assert!(matches!(&workspace.history[0].selection,
                    HistorySelection::Session(selected, view) if selected == &row && *view == mode));
                assert_eq!(
                    workspace.history[0].page.ui.selected_title(),
                    Some(if mode == SessionView::Changes {
                        "Changes"
                    } else {
                        "Activity"
                    })
                );
            }
        }
        press(&mut workspace, &sender, KeyCode::Tab);
        assert!(matches!(
            requests.try_recv(),
            Ok(WorkspaceRequest::History {
                selection: HistorySelection::Session(_, SessionView::Usage),
                ..
            })
        ));
    }

    #[test]
    fn roster_titles_fit_terminal_cells_and_keep_secondary_identity() {
        assert_eq!(roster_cell("調査中", 4), "調…");
        assert_eq!(roster_cell("e\u{301}clair", 4), "e\u{301}cl…");
        let mut titled = session("harness.codex", "source-session", "running", None);
        titled.task_title =
            Some("調査 tracing and verify the very long agent session release title".into());
        let mut agents = AgentList::default();
        agents.update(catalog(vec![
            titled,
            session("harness.pi", "only-structural", "completed", None),
        ]));
        for (width, height) in [(120, 32), (60, 18)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| draw_agents(frame, &mut agents, false, None))
                .unwrap();
            let text = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            assert!(text.contains("AGENTURM"), "{text}");
            assert!(text.contains("tracing and verify"), "{text}");
            if width == 60 {
                assert!(text.contains('…'), "{text}");
            }
            if width >= 120 {
                assert!(text.contains("Codex"), "{text}");
            }
            assert!(text.contains("Pi session"), "{text}");
        }
    }

    #[test]
    fn native_names_context_and_duplicates_are_readable_at_every_supported_size() {
        let mut first = session(
            "harness.codex.11111111111111111111111111111111",
            "opaque-one",
            "running",
            None,
        );
        first.task_title = Some("Release checks".into());
        first.project_path = Some("/work/agenturm".into());
        first.project_origin = Some(ProjectOrigin::NativeRecordedWorkspace);
        first.native_context = Some(Box::new(NativeSessionContext {
            agent_name: Some("Mira".into()),
            agent_role: Some("reviewer".into()),
            model_provider: Some("openai".into()),
            ..NativeSessionContext::default()
        }));
        let mut second = first.clone();
        second.session_id = "opaque-two".into();
        second.native_context.as_mut().unwrap().agent_name = Some("Sol".into());
        first.updated_at_unix_ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64;
        second.updated_at_unix_ns = first.updated_at_unix_ns;
        let mut agents = AgentList::default();
        agents.update(catalog(vec![first, second]));
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| draw_agents(frame, &mut agents, false, None))
                .unwrap();
            let text = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            for expected in ["Release checks", "Session 1", "Session 2"] {
                assert!(
                    text.contains(expected),
                    "{width}x{height}: {expected}: {text}"
                );
            }
            assert!(
                text.matches("Release checks").count() >= 2,
                "{width}x{height}: duplicate rows must both render: {text}"
            );
            assert!(!text.contains("Same name"), "{width}x{height}: {text}");
            if width >= 120 {
                // Worker context lives in the selected-task pane, not on every
                // roster row.
                assert!(text.contains("Agent Mira"), "{width}x{height}: {text}");
                assert!(text.contains("/work/agenturm"), "{width}x{height}: {text}");
            }
            assert!(text.contains("Working"), "{width}x{height}: {text}");
            assert!(!text.contains('○'), "{width}x{height}: {text}");
            assert!(!text.contains("! "), "{width}x{height}: {text}");
            assert!(
                !text.contains("opaque-one"),
                "IDs belong in inspector/copy: {text}"
            );
            assert!(
                !text.contains("opaque-two"),
                "IDs belong in inspector/copy: {text}"
            );
        }
    }

    #[test]
    fn wide_command_center_keeps_task_list_and_selected_details_visible() {
        let mut task = session("harness.codex", "private-session-id", "running", None);
        task.task_title = Some("Repair retry handling".into());
        task.project_path = Some("/work/agenturm".into());
        task.project_origin = Some(ProjectOrigin::NativeRecordedWorkspace);
        task.native_context = Some(Box::new(NativeSessionContext {
            model_provider: Some("openai".into()),
            last_activity: Some("Recorded shell activity".into()),
            ..NativeSessionContext::default()
        }));
        let mut agents = AgentList::default();
        agents.update(catalog(vec![task]));
        let mut terminal = Terminal::new(TestBackend::new(160, 32)).unwrap();
        terminal
            .draw(|frame| draw_agents(frame, &mut agents, false, None))
            .unwrap();
        let text = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        for expected in [
            "AGENTURM",
            "WORKING",
            "Repair retry handling",
            "Selected task",
            "Project",
            "/work/agenturm",
            "Permission history",
            "Prompt history",
            "Session activity",
            "Recent activity",
            "Recorded shell activity",
        ] {
            assert!(text.contains(expected), "missing {expected}: {text}");
        }
        assert_eq!(text.matches("Repair retry handling").count(), 2, "{text}");
        assert!(!text.contains("private-session-id"), "{text}");
    }

    #[test]
    fn command_center_layout_switches_cleanly_at_the_master_detail_breakpoint() {
        for (width, height, split) in [
            (119, 32, false),
            (120, 32, true),
            (121, 32, true),
            (160, 23, false),
            (160, 24, true),
            (160, 18, false),
        ] {
            let mut task = session("harness.codex", "layout-session", "running", None);
            task.task_title = Some("Keep title readable".into());
            let mut agents = AgentList::default();
            agents.update(catalog(vec![task]));
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| draw_agents(frame, &mut agents, false, None))
                .unwrap();
            let text = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            assert!(text.contains("Keep title readable"), "{width}: {text}");
            assert_eq!(text.contains("Selected task"), split, "{width}: {text}");
        }
    }

    #[test]
    fn command_center_explains_its_minimum_terminal_size() {
        for (width, height) in [(59, 24), (60, 17)] {
            let mut agents = AgentList::default();
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| draw_agents(frame, &mut agents, false, None))
                .unwrap();
            let text = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            assert!(
                text.contains("Terminal too small"),
                "{width}x{height}: {text}"
            );
            assert!(text.contains("60×18"), "{width}x{height}: {text}");
            assert!(
                !text.contains("Agenturm command center"),
                "{width}x{height}: {text}"
            );
        }
    }

    #[test]
    fn show_more_selection_does_not_leave_the_previous_task_in_the_detail_pane() {
        let mut page = catalog(vec![session("harness.codex", "older-row", "running", None)]);
        page.older = Some(SessionCursor {
            harness_id: "harness.codex".into(),
            session_id: "older-row".into(),
            updated_at_unix_ns: 1,
            snapshot_id: 9.into(),
        });
        let mut agents = AgentList::default();
        agents.update(page);
        agents.show_more_selected = true;
        let mut terminal = Terminal::new(TestBackend::new(160, 32)).unwrap();
        terminal
            .draw(|frame| draw_agents(frame, &mut agents, false, None))
            .unwrap();
        let text = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(text.contains("Older tasks"), "{text}");
        assert!(!text.contains("Selected task"), "{text}");
    }

    #[test]
    fn task_titles_inherit_the_same_row_background_as_status_and_context() {
        let mut alpha = session("harness.codex", "alpha", "running", None);
        alpha.task_title = Some("First task".into());
        alpha.updated_at_unix_ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64;
        let mut beta = session("harness.codex", "beta", "completed", None);
        beta.task_title = Some("Second task".into());
        beta.native_context = Some(Box::new(NativeSessionContext {
            agent_role: Some("reviewer".into()),
            ..Default::default()
        }));
        let mut agents = AgentList::default();
        agents.update(catalog(vec![alpha, beta]));
        for (width, height) in [(120, 32), (60, 18)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| draw_agents(frame, &mut agents, false, None))
                .unwrap();
            let buffer = terminal.backend().buffer();
            let row = (0..height)
                .find(|&y| {
                    (0..width)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                        .contains("Second task")
                })
                .expect("the second task is visible");
            let line: String = (0..width).map(|x| buffer[(x, row)].symbol()).collect();
            let title_x = line
                .find("Second task")
                .map(|index| line[..index].cell_width())
                .unwrap();
            let status_x = line
                .rfind("Completed")
                .map(|index| line[..index].cell_width())
                .unwrap_or_else(|| panic!("no Completed status at {width}x{height}: {line:?}"));
            assert_eq!(buffer[(title_x, row)].bg, buffer[(status_x, row)].bg);
            assert_eq!(
                buffer[(title_x, row)].bg,
                buffer[(title_x, row + 1)].bg,
                "{width}x{height}: second line shares the row background"
            );
        }
    }

    #[test]
    fn native_rename_reorders_rows_without_changing_exact_selection_or_inspector_binding() {
        let mut selected = session("harness.codex.alpha", "shared", "running", None);
        selected.task_title = Some("Before rename".into());
        selected.project_path = Some("/work/z-project".into());
        selected.project_origin = Some(ProjectOrigin::NativeRecordedWorkspace);
        let other = session("harness.codex.beta", "shared", "completed", None);
        let mut workspace = Workspace::new();
        workspace
            .agents
            .update(catalog(vec![selected.clone(), other.clone()]));
        let exact = session_key(&selected);
        workspace.agents.apply_filters(Some(&exact));
        selected.task_title = Some("After rename".into());
        selected.project_path = Some("/work/a-project".into());
        workspace.agents.update(catalog(vec![other, selected]));
        assert_eq!(session_key(workspace.agents.current().unwrap()), exact);
        let (sender, requests) = mpsc::channel();
        assert!(!press(&mut workspace, &sender, KeyCode::Enter));
        let Ok(WorkspaceRequest::History {
            selection: HistorySelection::Session(row, SessionView::Overview),
            ..
        }) = requests.try_recv()
        else {
            panic!("expected exact session inspector request")
        };
        assert_eq!(session_key(&row), exact);
        assert_eq!(row.task_title.as_deref(), Some("After rename"));
        assert_eq!(row.project_path.as_deref(), Some("/work/a-project"));
    }

    #[test]
    fn primary_names_prefer_tasks_then_native_nicknames_then_human_context() {
        let mut row = session("harness.codex", "opaque-id", "running", None);
        row.native_context = Some(Box::new(NativeSessionContext {
            agent_name: Some("Nash".into()),
            agent_role: Some("worker".into()),
            ..NativeSessionContext::default()
        }));
        assert_eq!(row.display_name(), "Nash");
        row.task_title = Some("Finish migration".into());
        assert_eq!(row.display_name(), "Finish migration");
        row.task_title = None;
        row.worker_id = Some("opaque-id".into());
        row.native_context.as_mut().unwrap().agent_name = None;
        assert_eq!(row.display_name(), "Codex worker");
        assert!(!row.display_name().contains("opaque-id"));
    }

    #[test]
    fn sections_precede_group_recency_and_delegates_group_under_parent() {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64;
        let mut parent = session("harness.codex", "parent", "completed", None);
        parent.updated_at_unix_ns = now - 100_000_000_000;
        parent.project_path = Some("/work/alpha".into());
        parent.project_origin = Some(ProjectOrigin::NativeRecordedWorkspace);
        let mut child = session("harness.codex", "child", "running", Some("parent"));
        child.updated_at_unix_ns = now - 20_000_000_000;
        child.project_path = parent.project_path.clone();
        child.project_origin = parent.project_origin;
        let mut other = session("harness.pi", "other", "running", None);
        other.updated_at_unix_ns = now - 50_000_000_000;
        other.project_path = Some("/work/beta".into());
        other.project_origin = Some(ProjectOrigin::NativeRecordedWorkspace);
        let mut agents = AgentList::default();
        agents.update(catalog(vec![parent.clone(), other.clone(), child.clone()]));
        let ids = |agents: &AgentList| {
            agents
                .visible
                .iter()
                .map(|item| {
                    agents.catalog.as_ref().unwrap().sessions[item.index]
                        .session_id
                        .clone()
                })
                .collect::<Vec<_>>()
        };
        // Actionable Working work precedes Completed work; delegates start
        // expanded and remain independently inspectable.
        assert_eq!(ids(&agents), ["child", "other", "parent"]);
        let identity = session_key(&other);
        agents.apply_filters(Some(&identity));
        assert_eq!(session_key(agents.current().unwrap()), identity);

        // Same-section delegates group under their parent regardless of the
        // child's newer timestamp; explicit collapse hides only the subtree.
        let mut same_parent = session("harness.codex", "same-parent", "running", None);
        same_parent.updated_at_unix_ns = now - 100_000_000_000;
        let mut same_child = session(
            "harness.codex",
            "same-child",
            "running",
            Some("same-parent"),
        );
        same_child.updated_at_unix_ns = now - 20_000_000_000;
        let mut third = session("harness.pi", "third", "running", None);
        third.updated_at_unix_ns = now - 50_000_000_000;
        agents.update(catalog(vec![same_parent, same_child, third]));
        assert_eq!(ids(&agents), ["third", "same-parent", "same-child"]);
        let parent_pos = agents
            .visible
            .iter()
            .position(|item| {
                agents.catalog.as_ref().unwrap().sessions[item.index].session_id == "same-parent"
            })
            .unwrap();
        agents.selection.select(Some(parent_pos));
        agents.expand(false);
        assert_eq!(ids(&agents), ["third", "same-parent"]);
        assert!(
            agents
                .collapsed
                .contains(&("harness.codex".into(), "same-parent".into()))
        );
        agents.expand(true);
        assert_eq!(ids(&agents), ["third", "same-parent", "same-child"]);

        // A state transition preserves the selected identity while moving it
        // into the correct target section.
        let mut reprioritized = other;
        reprioritized.updated_at_unix_ns = now;
        reprioritized.state = Some("completed".into());
        agents.update(catalog(vec![child, reprioritized, parent]));
        assert_eq!(session_key(agents.current().unwrap()), identity);
    }

    #[test]
    fn roster_search_matches_the_visible_activity_without_renaming_the_owner() {
        let mut row = session("harness.claude.selected", "opaque-id", "completed", None);
        row.project_path = Some("/work/alpha-project".into());
        row.project_origin = Some(ProjectOrigin::NativeRecordedWorkspace);
        row.native_context = Some(Box::new(NativeSessionContext {
            agent_name: Some("Mira".into()),
            agent_role: Some("reviewer".into()),
            model_provider: Some("anthropic".into()),
            last_activity: Some("MCP tool call".into()),
            ..NativeSessionContext::default()
        }));
        let mut agents = AgentList::default();
        agents.update(catalog(vec![row]));
        for query in ["MIRA", "reviewer", "anthropic", "alpha-project", "mcp tool"] {
            agents.search = query.into();
            agents.apply_filters(None);
            assert_eq!(agents.visible.len(), 1, "{query}");
            assert_eq!(command_center::name(agents.current().unwrap()), "Mira");
        }
        agents.search = "absent".into();
        agents.apply_filters(None);
        assert!(agents.visible.is_empty());
    }

    #[test]
    fn scoped_evidence_views_keep_the_selected_inspector_on_pending_and_error() {
        for kind in [
            WorkspaceView::Activity,
            WorkspaceView::Findings,
            WorkspaceView::Host,
            WorkspaceView::Usage,
            WorkspaceView::Traces,
        ] {
            let selection = HistorySelection::All(kind);
            let (title, inspector) = pending_evidence_titles(&selection).unwrap();
            let spec = EvidenceSpec {
                title,
                inspector,
                columns: &[("Type", 1), ("Recorded value", 2)],
                empty: "No recorded evidence on this page.",
            };
            let id = ExtensionId::parse("fixture.evidence").unwrap();
            for (width, height) in [(120, 32), (80, 24), (60, 18)] {
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                let mut workspace = Workspace::new();
                let mut draw = |workspace: &mut Workspace| {
                    terminal
                        .draw(|frame| draw_workspace(frame, workspace))
                        .unwrap();
                    terminal
                        .backend()
                        .buffer()
                        .content()
                        .chunks(usize::from(width))
                        .map(|line| line.iter().map(|cell| cell.symbol()).collect::<String>())
                        .collect::<Vec<_>>()
                };
                let build_page = |table| HistoryPage {
                    features: Default::default(),
                    history_identity: None,
                    snapshot: Snapshot {
                        observations_truncated: true,
                        panes: [(
                            id.clone(),
                            agenturm_kernel::PaneModel {
                                title: title.into(),
                                rows: Vec::new(),
                            },
                        )]
                        .into(),
                        ..Snapshot::default()
                    },
                    turns: Vec::new(),
                    initial_pane: Some(id.clone()),
                    review_pane: None,
                    operation_details: Vec::new(),
                    private_telemetry_history: None,
                    operation_tables: Default::default(),
                    evidence_tables: [(id.clone(), table)].into(),
                };
                workspace.pending = Some(Change::Open(selection.clone()));
                let loading = draw(&mut workspace).join("\n");
                assert!(loading.contains("Loading history…"));
                assert!(!loading.contains("Waiting for recorded evidence"));
                assert!(!loading.contains("No recorded evidence"));

                workspace.finish(Ok(WorkspaceResponse::History(build_page(
                    spec.table(Vec::new()),
                ))));
                let empty = draw(&mut workspace).join("\n");
                assert!(empty.contains("No recorded evidence"));
                assert!(empty.contains(inspector));

                workspace.history.clear();
                workspace.pending = Some(Change::Open(selection.clone()));
                let rows = (0..24)
                    .map(|index| EvidenceRow {
                        cells: vec!["Fixture".into(), format!("Observation {index}")],
                        details: std::iter::once(MetricRow {
                            label: "Selected identity".into(),
                            value: format!("Scoped event {index}"),
                        })
                        .chain((0..39).map(|detail| MetricRow {
                            label: "Detail".into(),
                            value: format!("Field {detail} on event {index}"),
                        }))
                        .collect(),
                    })
                    .collect();
                workspace.finish(Ok(WorkspaceResponse::History(build_page(spec.table(rows)))));
                let initial = draw(&mut workspace);
                let detail_top = initial
                    .iter()
                    .position(|line| line.contains(inspector))
                    .unwrap();
                assert_eq!(detail_top == 2, width >= 96);
                assert!(initial[0].contains("partial page"));
                let model = &mut workspace.history.last_mut().unwrap().page.ui;
                for _ in 0..28 {
                    model.scroll_down();
                }
                let populated = draw(&mut workspace).join("\n");
                assert!(populated.contains("› Fixture"));
                assert!(populated.contains("Observation 23"));
                assert!(populated.contains("Scoped event 23"));
                assert!(!populated.contains("Scoped event 0"));

                let (sender, _) = mpsc::channel();
                let key = |workspace: &mut Workspace, code| {
                    assert!(
                        !workspace.key(&sender, event::KeyEvent::new(code, KeyModifiers::NONE))
                    );
                };
                key(&mut workspace, KeyCode::Enter);
                let expanded = draw(&mut workspace).join("\n");
                assert!(expanded.contains("Scoped event 23"));
                assert!(expanded.contains("PgUp/PgDn"));
                assert!(!expanded.contains("Observation 23"));
                for _ in 0..5 {
                    key(&mut workspace, KeyCode::PageDown);
                }
                let last = draw(&mut workspace).join("\n");
                assert!(last.contains("Field 38 on event 23"));
                assert!(!last.contains("Scoped event 23"));
                for _ in 0..5 {
                    key(&mut workspace, KeyCode::PageUp);
                }
                assert!(draw(&mut workspace).join("\n").contains("Scoped event 23"));
                key(&mut workspace, KeyCode::Esc);
                assert_eq!(draw(&mut workspace).join("\n"), populated);

                workspace.pending = Some(Change::OlderHistory);
                let pending = draw(&mut workspace).join("\n");
                assert!(pending.contains("Loading history…"));
                assert!(pending.contains("Scoped event 23"));
                workspace.finish(Err("History unavailable · Fixture read failed".into()));
                let error = draw(&mut workspace).join("\n");
                assert!(error.contains("Fixture read failed"));
                assert!(error.contains("Scoped event 23"));
                assert!(error.contains(inspector));
            }
        }
    }

    #[test]
    fn escape_closes_help_without_losing_agent_or_inspector_focus() {
        for (width, height) in [(120, 32), (60, 18)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut workspace = Workspace::new();
            let (sender, requests) = mpsc::channel();
            let press = |workspace: &mut Workspace, code| {
                workspace.key(&sender, event::KeyEvent::new(code, KeyModifiers::NONE))
            };
            let mut frame = |workspace: &mut Workspace| {
                terminal
                    .draw(|frame| draw_workspace(frame, workspace))
                    .unwrap();
                terminal.backend().buffer().clone()
            };
            let visible = |buffer: &ratatui::buffer::Buffer| {
                buffer
                    .content()
                    .iter()
                    .map(|cell| cell.symbol())
                    .collect::<String>()
            };
            let selected = session("harness.codex", "selected", "completed", None);
            let mut first = session("harness.codex", "first", "running", None);
            first.updated_at_unix_ns = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos() as u64;
            workspace
                .agents
                .update(catalog(vec![first, selected.clone()]));
            assert!(!press(&mut workspace, KeyCode::Down));
            assert_eq!(workspace.agents.current(), Some(&selected));
            let agents = frame(&mut workspace);

            assert!(!press(&mut workspace, KeyCode::F(1)));
            assert!(visible(&frame(&mut workspace)).contains("Esc, F1 or ? close help"));
            assert!(!press(&mut workspace, KeyCode::Up));
            assert!(!press(&mut workspace, KeyCode::Esc));
            assert_eq!(workspace.agents.current(), Some(&selected));
            assert_eq!(frame(&mut workspace), agents);

            assert!(!press(&mut workspace, KeyCode::Enter));
            let WorkspaceRequest::History {
                selection, before, ..
            } = requests.try_recv().unwrap()
            else {
                panic!("expected selected session history");
            };
            assert!(before.is_none());
            assert!(
                matches!(selection, HistorySelection::Session(ref session, _) if session == &selected)
            );
            let panes = ["Activity", "Usage"]
                .into_iter()
                .map(|title| {
                    let id =
                        agenturm_kernel::ExtensionId::parse(title.to_ascii_lowercase()).unwrap();
                    let pane = agenturm_kernel::PaneModel {
                        title: title.into(),
                        rows: (0..40)
                            .map(|index| MetricRow {
                                label: format!("Evidence {index}"),
                                value: index.to_string(),
                            })
                            .collect(),
                    };
                    (id, pane)
                })
                .collect();
            workspace.finish(Ok(WorkspaceResponse::History(HistoryPage {
                features: Default::default(),
                history_identity: None,
                snapshot: Snapshot {
                    panes,
                    ..Snapshot::default()
                },
                turns: Vec::new(),
                initial_pane: None,
                review_pane: None,
                operation_details: Vec::new(),
                private_telemetry_history: None,
                operation_tables: Default::default(),
                evidence_tables: Default::default(),
            })));
            let _ = frame(&mut workspace);
            // The section opens ready to scroll.
            assert!(!press(&mut workspace, KeyCode::Down));
            assert_eq!(
                workspace.history[0].page.ui.selected_title(),
                Some("Activity")
            );
            assert_eq!(workspace.history[0].page.ui.scroll, 1);
            let inspector = frame(&mut workspace);

            assert!(!press(&mut workspace, KeyCode::F(1)));
            assert!(visible(&frame(&mut workspace)).contains("Esc, F1 or ? close help"));
            assert!(!press(&mut workspace, KeyCode::Left));
            assert!(!press(&mut workspace, KeyCode::Esc));
            assert_eq!(workspace.history.len(), 1);
            assert_eq!(frame(&mut workspace), inspector);

            assert!(!press(&mut workspace, KeyCode::Esc));
            assert!(workspace.history.is_empty());
            assert_eq!(frame(&mut workspace), agents);
            assert!(!press(&mut workspace, KeyCode::F(1)));
            assert!(press(&mut workspace, KeyCode::Char('q')));
        }
    }

    #[test]
    fn agents_search_keeps_the_selected_source_when_session_ids_match() {
        let mut workspace = Workspace::new();
        let (sender, requests) = mpsc::channel();
        let selected = session("harness.codex", "d3-main", "completed", None);
        workspace.agents.update(catalog(vec![
            session("otlp.d3", "d3-main", "unknown", None),
            selected.clone(),
            session("harness.pi", "other", "running", None),
        ]));
        let press = |workspace: &mut Workspace, code| {
            workspace.key(&sender, event::KeyEvent::new(code, KeyModifiers::NONE))
        };
        let position = workspace
            .agents
            .visible
            .iter()
            .position(|item| {
                workspace.agents.catalog.as_ref().unwrap().sessions[item.index] == selected
            })
            .unwrap();
        workspace.agents.selection.select(Some(position));
        assert_eq!(workspace.agents.current(), Some(&selected));
        assert!(!press(&mut workspace, KeyCode::Char('/')));
        for ch in "d3-main".chars() {
            assert!(!press(&mut workspace, KeyCode::Char(ch)));
            assert_eq!(workspace.agents.current(), Some(&selected));
        }
        assert!(!press(&mut workspace, KeyCode::Esc));
        assert_eq!(workspace.agents.visible.len(), 2);
        assert_eq!(workspace.agents.current(), Some(&selected));
        assert!(!press(&mut workspace, KeyCode::Char('a')));
        assert_eq!(workspace.agents.visible.len(), 3);
        assert_eq!(workspace.agents.current(), Some(&selected));
        assert!(!press(&mut workspace, KeyCode::Enter));
        assert!(
            matches!(requests.try_recv().unwrap(), WorkspaceRequest::History {
            selection: HistorySelection::Session(ref session, _), before: None, ..
        } if session == &selected)
        );
    }

    #[test]
    fn tree_collapses_only_explicit_unambiguous_children() {
        let child_source = format!("harness.codex.{}", "a".repeat(32));
        let parent_source = format!("harness.codex.{}", "b".repeat(32));
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64;
        let mut child = session(&child_source, "child", "running", Some("parent"));
        child.updated_at_unix_ns = now;
        let mut parent = session(&parent_source, "parent", "running", None);
        parent.updated_at_unix_ns = now;
        let mut other_parent = session("harness.pi", "parent", "running", None);
        other_parent.updated_at_unix_ns = now;
        let mut agents = AgentList::default();
        agents.update(catalog(vec![child, parent, other_parent]));
        assert_eq!(
            agents
                .visible
                .iter()
                .map(|row| (row.index, row.depth))
                .collect::<Vec<_>>(),
            [(1, 0), (0, 1), (2, 0)],
            "delegated child starts expanded under its unambiguous parent"
        );
        agents.expand(false);
        assert_eq!(
            agents
                .visible
                .iter()
                .map(|row| row.index)
                .collect::<Vec<_>>(),
            [1, 2]
        );
        agents.expand(true);
        assert_eq!(agents.visible.len(), 3);
        agents.toggle_tree();
        assert_eq!(agents.visible[0].index, 0);
        assert_eq!(agents.current().unwrap().harness_id, parent_source);
    }

    #[test]
    fn selection_and_review_filter_use_source_and_session() {
        let row = session("harness.codex", "same", "completed", None);
        let other = session("harness.pi", "same", "completed", None);
        let mut agents = AgentList::default();
        agents.update(catalog(vec![row.clone(), other.clone()]));
        agents.move_selection(true);
        let mut reviewed = other;
        reviewed.reviewed = true;
        agents.update(catalog(vec![reviewed, row]));
        assert_eq!(agents.current().unwrap().harness_id, "harness.pi");
        agents.filter = Filter::ToReview;
        agents.apply_filters(None);
        assert_eq!(agents.current().unwrap().harness_id, "harness.codex");
        assert_eq!(agents.visible.len(), 1);
    }

    #[test]
    fn attention_filter_keeps_seen_requests_and_excludes_generic_waits() {
        let mut open = session("harness.kiro", "open", "waiting", None);
        let mut request = pending_request(&open);
        request.reason = "kiro_interaction_pending".into();
        request.seen = true;
        open.pending_requests.push(request);
        let waiting = session("harness.codex", "waiting", "waiting", None);
        let failed = session("harness.pi", "failed", "failed", None);
        let interrupted = session("harness.codex", "interrupted", "interrupted", None);
        let blocked = session("harness.codex", "blocked", "blocked", None);

        assert!(Filter::Attention.accepts(&open));
        assert!(
            Filter::Attention.accepts(&waiting),
            "the shared lifecycle treats recorded waiting as a response wait"
        );
        assert!(Filter::Attention.accepts(&failed));
        assert!(Filter::Attention.accepts(&interrupted));
        assert!(Filter::Attention.accepts(&blocked));
        assert!(
            command_center::attention_context(&open)
                .unwrap()
                .starts_with("Input requested")
        );
        let mut second = pending_request(&open);
        second.event_id = "second".into();
        second.reason = "native_user_input_request".into();
        open.pending_requests.push(second);
        let context = command_center::attention_context(&open).unwrap();
        assert!(
            context.starts_with("Input requested · 2 open · "),
            "{context}"
        );
        assert_eq!(
            command_center::outcome_context(&interrupted).as_deref(),
            Some("Run interrupted — inspect last activity")
        );
        let mut cancelled = session("harness.codex", "cancelled", "cancelled", None);
        cancelled.reason = Some("user_cancelled".into());
        assert_eq!(
            command_center::outcome_context(&cancelled).as_deref(),
            Some("Run cancelled · User Cancelled")
        );
    }

    #[test]
    fn roster_permissions_shortcut_opens_the_exact_selected_session() {
        let row = session("harness.codex", "chosen", "running", None);
        let (sender, receiver) = mpsc::channel();
        let mut workspace = Workspace::new();
        workspace.agents.update(catalog(vec![row.clone()]));
        press(&mut workspace, &sender, KeyCode::Char('M'));
        assert!(matches!(
            receiver.try_recv(),
            Ok(WorkspaceRequest::History { selection: HistorySelection::Session(found, SessionView::Permissions), .. })
                if session_key(&found) == session_key(&row)
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn roster_locate_dispatches_only_the_selected_main_session_request() {
        let mut row = session("harness.codex", "one", "waiting", None);
        let request = pending_request(&row);
        let mut worker = request.clone();
        worker.owner.worker = Some("worker-a".into());
        worker.timestamp += 1;
        row.pending_requests.push(worker);
        let (sender, receiver) = mpsc::channel();
        let mut workspace = Workspace::new();
        workspace.agents.update(catalog(vec![row.clone()]));
        press(&mut workspace, &sender, KeyCode::Char('L'));
        assert!(
            receiver.try_recv().is_err(),
            "must not guess a worker terminal"
        );
        row.pending_requests.push(request.clone());
        workspace.agents.update(catalog(vec![row]));
        press(&mut workspace, &sender, KeyCode::Char('L'));
        assert!(matches!(
            receiver.try_recv(),
            Ok(WorkspaceRequest::Work(WorkCommand::Locate(found))) if found == request
        ));
    }

    #[test]
    fn selecting_session_survives_attention_reorder() {
        let selected = session("harness.pi", "alpha", "running", None);
        let other = session("harness.codex", "zeta", "running", None);
        let mut agents = AgentList {
            flat: true,
            grouping: command_center::Grouping::None,
            ..AgentList::default()
        };
        agents.update(catalog(vec![selected.clone(), other.clone()]));
        agents.move_selection(true);
        assert_eq!(
            agents.current().map(session_key),
            Some(session_key(&selected))
        );

        let mut newly_attention = selected.clone();
        newly_attention
            .pending_requests
            .push(pending_request(&newly_attention));
        agents.update(catalog(vec![other.clone(), newly_attention]));

        assert_eq!(
            agents.current().map(session_key),
            Some(session_key(&selected))
        );
        assert_eq!(
            agents.visible[0].index, 1,
            "open request sorts ahead of ordinary work"
        );
    }

    #[test]
    fn dashboard_shows_scoped_session_at_both_viewport_sizes() {
        for (width, height) in [(60, 18), (100, 24)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut agents = AgentList::default();
            agents.update(catalog(vec![session(
                "harness.codex",
                "sample-session",
                "interrupted",
                None,
            )]));
            terminal
                .draw(|frame| draw_agents(frame, &mut agents, false, None))
                .unwrap();
            let screen = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            for text in ["AGENTURM", "Codex session", "Interrupted", "Enter inspect"] {
                assert!(screen.contains(text), "{text} missing at {width} columns");
            }
            assert!(!screen.contains("Session inspector"));
        }
    }
    #[test]
    fn partial_request_coverage_exposes_last_state_without_claiming_current_status() {
        for (state, filter) in [
            ("running", Filter::Active),
            ("completed", Filter::Finished),
            ("idle", Filter::Inactive),
        ] {
            let mut row = session("fixture.reader", "one", state, None);
            row.pending_status_known = false;
            assert!(matches!(
                command_center::status(&row),
                command_center::RosterStatus::LastReported(_)
            ));
            assert!(!filter.accepts(&row));
            row.pending_requests.push(pending_request(&row));
            assert!(!filter.accepts(&row));
        }
    }

    #[test]
    fn failed_codex_session_shows_its_classified_cause() {
        let mut row = session("harness.codex.failed", "failed", "failed", None);
        row.reason = Some("codex_network_permission_revoked".into());
        assert_eq!(
            command_center::outcome_context(&row).as_deref(),
            Some("Run failed · Network permission revoked")
        );
        row.reason = Some("codex_task_failed".into());
        assert_eq!(
            command_center::outcome_context(&row).as_deref(),
            Some("Run failed · Unclassified task failure")
        );
    }

    #[test]
    fn worker_failure_is_attention_without_changing_parent_lifecycle() {
        let mut row = session("harness.claude", "parent", "running", None);
        row.worker_failures.push(WorkerOutcome {
            worker_id: "worker-1".into(),
            turn_id: Some("turn-2".into()),
            state: "failed".into(),
            reason: Some("claude_error".into()),
        });
        assert_eq!(row.state.as_deref(), Some("running"));
        assert!(Filter::Attention.accepts(&row));
        assert!(failed_or_interrupted_run(&row));
        assert_eq!(
            command_center::outcome_context(&row).as_deref(),
            Some("Worker failed · worker-1 · turn turn-2")
        );
    }

    #[test]
    fn worker_interruption_is_attention_and_keeps_its_distinct_label() {
        let mut row = session("harness.pi", "parent", "running", None);
        row.worker_failures.push(WorkerOutcome {
            worker_id: "worker-pi".into(),
            turn_id: Some("turn-3".into()),
            state: "interrupted".into(),
            reason: Some("pi_stop_aborted".into()),
        });
        assert_eq!(row.state.as_deref(), Some("running"));
        assert!(Filter::Attention.accepts(&row));
        assert!(failed_or_interrupted_run(&row));
        assert_eq!(
            command_center::outcome_context(&row).as_deref(),
            Some("Worker interrupted · worker-pi · turn turn-3")
        );
    }

    #[test]
    fn stale_running_lifecycle_is_last_reported_and_leaves_active_work() {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64;
        let mut row = session("fixture.reader", "old", "running", None);
        row.updated_at_unix_ns = now.saturating_sub(3 * 60 * 60 * 1_000_000_000);
        assert!(matches!(
            command_center::status(&row),
            command_center::RosterStatus::LastReported("Running")
        ));
        assert!(!Filter::Active.accepts(&row));
        row.updated_at_unix_ns = now.saturating_sub(5 * 60 * 1_000_000_000);
        assert!(matches!(
            command_center::status(&row),
            command_center::RosterStatus::Badge("Working")
        ));
        assert!(Filter::Active.accepts(&row));
    }

    #[test]
    fn finished_filter_excludes_older_terminal_when_newer_turn_is_active() {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64;
        let mut row = session("harness.fixture", "older-terminal", "completed", None);
        row.turn_id = Some("turn-1".into());
        row.updated_at_unix_ns = now;
        row.home_evidence.review = Some(Box::new(HomeReview {
            turn: RecordedTurn {
                harness_id: row.harness_id.clone(),
                session_id: row.session_id.clone(),
                turn_id: "turn-2".into(),
                worker_id: None,
                snapshot_id: row.snapshot_id,
                observed_at_unix_ns: now + 1,
                lifecycle: Some(("running".into(), None)),
            },
            changed_at_unix_ns: now + 1,
            summary: Some("Newer turn is active".into()),
        }));
        let assessment = crate::lifecycle::assess_session(&row);
        assert_eq!(assessment.state, crate::lifecycle::LifecycleState::Working);
        assert!(!Filter::Finished.accepts(&row));
        assert!(Filter::Active.accepts(&row));
        assert_eq!(crate::outcome::agent_outcome(&row).status_label, "Working");
    }

    #[test]
    fn command_center_sections_and_counts_only_evidenced_states() {
        let mut first = session("harness.codex", "a-session", "running", None);
        first.task_title = Some("Implement checkpoint ordering".into());
        first.project_path = Some("/projects/alpha".into());
        first.project_origin = Some(ProjectOrigin::OperatorTaskWorkspace);
        first.updated_at_unix_ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64;
        let mut second = session("harness.pi", "b-session", "completed", None);
        second.project_path = Some("/projects/beta".into());
        second.project_origin = Some(ProjectOrigin::OperatorTaskWorkspace);
        let rows = vec![
            second,
            first,
            session("harness.codex", "needs", "waiting", None),
            session("harness.codex", "inactive", "idle", None),
            session("harness.codex", "unknown", "unrecognized", None),
        ];
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let mut agents = AgentList::default();
            agents.update(catalog(rows.clone()));
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| draw_agents(frame, &mut agents, false, None))
                .unwrap();
            let text = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            for expected in [
                "AGENTURM",
                "1 needs attention · 1 working · 3 completed",
                "NEEDS ATTENTION",
                "WORKING",
                "COMPLETED",
                "Implement checkpoint ordering",
                "Inactive",
                "Unconfirmed",
            ] {
                assert!(
                    text.contains(expected),
                    "{expected} absent at {width}: {text}"
                );
            }
            if width >= 120 {
                for count in ["All 5", "Needs attention 1", "Working 1", "Completed 3"] {
                    assert!(text.contains(count), "{text}");
                }
                assert!(text.contains("Selected task"), "{text}");
            }
            assert!(!text.contains("Unknown"), "{text}");
            assert!(!text.contains("Session inspector"), "{text}");
        }
    }

    #[test]
    fn command_center_tab_filter_and_inspector_back_keep_exact_selection() {
        let (sender, receiver) = mpsc::channel();
        let mut workspace = Workspace::new();
        let mut first = session("harness.codex", "same", "waiting", None);
        first.pending_requests.push(pending_request(&first));
        let mut second = session("harness.pi", "same", "waiting", None);
        second.pending_requests.push(pending_request(&second));
        workspace.agents.update(catalog(vec![
            first,
            second,
            session("harness.pi", "other", "completed", None),
        ]));
        press(&mut workspace, &sender, KeyCode::Tab);
        assert_eq!(workspace.agents.filter, Filter::Attention);
        press(&mut workspace, &sender, KeyCode::Down);
        let selected = workspace.agents.current().unwrap().clone();
        press(&mut workspace, &sender, KeyCode::Char('G'));
        assert_eq!(workspace.agents.grouping, command_center::Grouping::Source);
        assert_eq!(workspace.agents.current(), Some(&selected));
        press(&mut workspace, &sender, KeyCode::Enter);
        let WorkspaceRequest::History {
            selection: HistorySelection::Session(requested, _),
            ..
        } = receiver.try_recv().unwrap()
        else {
            panic!("exact inspector request")
        };
        assert_eq!(selected, requested);
        workspace.finish(Ok(WorkspaceResponse::History(empty_history_page())));
        press(&mut workspace, &sender, KeyCode::Esc);
        assert_eq!(workspace.agents.current(), Some(&selected));
        assert_eq!(workspace.agents.filter, Filter::Attention);
        assert!(workspace.history.is_empty());
        assert_eq!(workspace.agents.grouping, command_center::Grouping::Source);
        press(&mut workspace, &sender, KeyCode::BackTab);
        assert_eq!(workspace.agents.filter, Filter::All);
    }

    pub(super) fn mouse_at(
        workspace: &mut Workspace,
        sender: &mpsc::Sender<WorkspaceRequest>,
        screen: &str,
        token: &str,
        kind: event::MouseEventKind,
    ) -> bool {
        let mut occurrences = screen.lines().enumerate().flat_map(|(row, line)| {
            line.match_indices(token)
                .map(move |(column, _)| (row as u16, line[..column].cell_width()))
        });
        let mut found = false;
        for (row, column) in occurrences.by_ref() {
            found = true;
            if workspace.mouse(
                sender,
                event::MouseEvent {
                    kind,
                    column,
                    row,
                    modifiers: KeyModifiers::NONE,
                },
            ) {
                return true;
            }
        }
        assert!(found, "{token:?} missing:\n{screen}");
        false
    }

    #[test]
    fn home_more_requests_appends_and_selects_the_first_new_pinned_occurrence() {
        let (sender, receiver) = mpsc::channel();
        let mut workspace = Workspace::new();
        let mut row = session("fixture.reader", "first", "paused", None);
        row.task_title = Some("Known title".into());
        let first = pending_request(&row);
        row.pending_requests = vec![first.clone()];
        let cursor = RequestContinuation {
            proof: first.proof.clone(),
            token: "opaque-first".into(),
        };
        let mut catalog = catalog(vec![row.clone()]);
        let older = SessionCursor {
            harness_id: row.harness_id.clone(),
            session_id: row.session_id.clone(),
            updated_at_unix_ns: 1,
            snapshot_id: row.snapshot_id,
        };
        catalog.older = Some(older.clone());
        catalog.request_continuation = Some(cursor.clone());
        workspace.agents.update(catalog);
        workspace.home.active = true;
        press(&mut workspace, &sender, KeyCode::End);
        let frame = workspace_text(&mut workspace, 60, 18);
        assert!(frame.contains("More requests"));
        let click = event::MouseEventKind::Down(event::MouseButton::Left);
        assert!(mouse_at(
            &mut workspace,
            &sender,
            &frame,
            "More requests",
            click
        ));
        assert!(
            matches!(receiver.try_recv(), Ok(WorkspaceRequest::MoreRequests(found)) if found == cursor)
        );
        let mut next_request = first.clone();
        next_request.event_id = "next-page-event".into();
        next_request.timestamp += 1;
        row.task_title = None;
        row.pending_requests.push(next_request.clone());
        let mut stale = cursor.clone();
        stale.proof.snapshot_id = 20.into();
        workspace.finish(Ok(WorkspaceResponse::MoreRequests {
            from: stale,
            rows: vec![row.clone()],
            next: None,
            partial: false,
        }));
        assert_eq!(workspace.agents.home_sections.needs_you.len(), 2);
        press(&mut workspace, &sender, KeyCode::Enter);
        assert!(
            matches!(receiver.try_recv(), Ok(WorkspaceRequest::MoreRequests(found)) if found == cursor)
        );
        workspace.finish(Ok(WorkspaceResponse::MoreRequests {
            from: cursor,
            rows: vec![row],
            next: None,
            partial: false,
        }));
        let loaded = workspace.agents.catalog.as_ref().unwrap();
        assert_eq!(loaded.older.as_ref(), Some(&older));
        assert!(loaded.request_continuation.is_none());
        assert_eq!(
            loaded.sessions[0].task_title.as_deref(),
            Some("Known title")
        );
        assert_eq!(loaded.sessions[0].pending_requests.len(), 2);
        assert_eq!(workspace.home_position(), 1);
        press(&mut workspace, &sender, KeyCode::Enter);
        assert_eq!(
            workspace.request_detail.as_ref().unwrap().request,
            next_request
        );
    }

    #[test]
    fn permission_timeline_keeps_the_decision_selected_and_pins_event_detail() {
        let (sender, receiver) = mpsc::channel();
        let mut workspace = Workspace::new();
        let mut owner = session("fixture.reader", "opaque-owner", "paused", None);
        owner.task_title = Some("Invoice rounding".into());
        let mut request = pending_request(&owner);
        request.owner.turn = Some("opaque-turn".into());
        owner.pending_requests = vec![request.clone()];
        workspace.agents.update(catalog(vec![owner]));
        workspace.home.active = true;
        workspace.home_open(&sender, 0);
        press(&mut workspace, &sender, KeyCode::Char('g'));
        assert!(matches!(receiver.try_recv(), Ok(WorkspaceRequest::History {
            selection: HistorySelection::PermissionTimeline(route), ..
        }) if route.live && route.owner == request.owner && route.request == Some(request.clone())));

        let proof = |n: u64| RequestProof {
            snapshot_id: n.into(),
            history_identity: request.proof.history_identity.clone(),
        };
        let event = |id: &str, kind, label: &str, n| PermissionEvent {
            reference: PermissionEventRef {
                owner: request.owner.clone(),
                event_id: id.into(),
                revision: 2,
                proof: proof(n),
            },
            linked_request: None,
            linked_decision: None,
            kind,
            timestamp: 1_000_000_000,
            label: label.into(),
            fields: Vec::new(),
        };
        let initial = event(
            "opaque-decision",
            PermissionEventKind::Decision,
            "Allowed",
            10,
        );
        let exit = event(
            "opaque-exit",
            PermissionEventKind::Outcome,
            "Execution succeeded",
            11,
        );
        let reply = |events, n| {
            let mut page = empty_history_page();
            page.features.permission_timeline = Some(Box::new(PermissionTimeline {
                events,
                proof: proof(n),
                partial: false,
            }));
            Ok(WorkspaceResponse::History(page))
        };
        workspace.finish(reply(vec![initial.clone()], 10));
        workspace.refresh_after = Instant::now();
        assert!(workspace.refresh_permissions_if_due(&sender, None));
        receiver.try_recv().unwrap();
        let mut decision = initial.clone();
        decision.reference.proof = proof(11);
        workspace.finish(reply(vec![decision.clone(), exit.clone()], 11));

        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let frame = workspace_text(&mut workspace, width, height);
            assert!(frame.contains("Permission history"));
            assert!(frame.contains("Execution succeeded"));
            assert!(!frame.contains("opaque-"));
        }
        press(&mut workspace, &sender, KeyCode::Enter);
        assert!(matches!(receiver.try_recv(), Ok(WorkspaceRequest::History {
            selection: HistorySelection::PermissionEvent(reference), ..
        }) if *reference == decision.reference));
        workspace.finish(reply(vec![decision], 11));
        assert!(!workspace.refresh_permissions_if_due(&sender, None));
        assert!(workspace_text(&mut workspace, 60, 18).contains("Permission event · pinned"));
        press(&mut workspace, &sender, KeyCode::Esc);
        press(&mut workspace, &sender, KeyCode::Down);
        press(&mut workspace, &sender, KeyCode::Enter);
        assert!(matches!(receiver.try_recv(), Ok(WorkspaceRequest::History {
            selection: HistorySelection::PermissionEvent(reference), ..
        }) if *reference == exit.reference));
        workspace.finish(Err(
            "This exact permission event is unavailable at its saved snapshot.".into(),
        ));
        assert!(
            workspace_text(&mut workspace, 80, 24).contains("unavailable at its saved snapshot")
        );
        press(&mut workspace, &sender, KeyCode::Esc);
        assert_eq!(workspace.request_detail.as_ref().unwrap().request, request);
        assert!(workspace.history.is_empty());
    }

    #[test]
    fn request_live_refresh_is_pinned_and_restores_the_exact_owner_after_resolution() {
        let (sender, receiver) = mpsc::channel();
        let mut workspace = Workspace::new();
        let mut owner = session("harness.codex", "first", "paused", None);
        owner.task_title = Some("Invoice rounding".into());
        owner.turn_id = Some("turn-scope".into());
        let mut first = pending_request(&owner);
        first.owner.turn.clone_from(&owner.turn_id);
        let mut sibling = first.clone();
        sibling.event_id = "different-request".into();
        sibling.timestamp += 1;
        owner.pending_requests = vec![first.clone(), sibling.clone()];
        workspace.agents.update(catalog(vec![owner.clone()]));
        workspace.home.active = true;
        workspace.home_open(&sender, 0);
        workspace.refresh_after = Instant::now();
        assert!(workspace.refresh_request_if_due(&sender, None));
        assert!(
            matches!(receiver.try_recv(), Ok(WorkspaceRequest::Work(WorkCommand::RequestStatus(found))) if *found == first)
        );
        let status = |request: &RequestEntry, status, at: u64| {
            Ok(WorkspaceResponse::Work(WorkResult::RequestStatus {
                request: Box::new(request.clone()),
                watermark: Some(at.into()),
                status,
            }))
        };
        workspace.finish(status(&first, RequestLiveStatus::Pending, 10));
        assert!(workspace_text(&mut workspace, 60, 18).contains("Awaiting response"));
        workspace.finish_request_status(&first, Err("disconnected".into()));
        let frame = workspace_text(&mut workspace, 60, 18);
        assert!(
            frame.contains("Awaiting response") && frame.contains("Request history incomplete")
        );
        workspace.finish_request_status(&first, status(&first, RequestLiveStatus::Working, 11));
        assert!(workspace_text(&mut workspace, 60, 18).contains("Working · request closed"));
        workspace.finish_request_status(&first, status(&first, RequestLiveStatus::Pending, 10));
        assert_eq!(
            workspace.request_detail.as_ref().unwrap().status,
            RequestLiveStatus::Working
        );
        press(&mut workspace, &sender, KeyCode::Esc);
        owner.pending_requests.remove(0);
        workspace.finish_refresh(Ok(WorkspaceResponse::Sessions(catalog(vec![
            owner.clone(),
        ]))));
        assert_eq!(
            workspace.home.subject.as_ref(),
            Some(&HomeSubject::Request(
                sibling.owner.clone(),
                sibling.event_id.clone(),
                sibling.revision
            ))
        );
        workspace.home_open(&sender, 0);
        workspace.finish_request_status(&first, status(&first, RequestLiveStatus::Working, 12));
        assert_eq!(workspace.request_detail.as_ref().unwrap().request, sibling);
        assert_eq!(
            workspace.request_detail.as_ref().unwrap().status,
            RequestLiveStatus::Pending
        );
        workspace.finish_request_status(&sibling, status(&sibling, RequestLiveStatus::Working, 12));
        press(&mut workspace, &sender, KeyCode::Esc);
        workspace
            .finish_request_status(&sibling, status(&sibling, RequestLiveStatus::ForReview, 13));
        assert!(workspace.request_detail.is_none());
        owner.pending_requests.clear();
        owner.state = Some("running".into());
        owner.updated_at_unix_ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64;
        owner.home_evidence.working_at_unix_ns = Some(owner.updated_at_unix_ns);
        workspace.finish_refresh(Ok(WorkspaceResponse::Sessions(catalog(vec![owner]))));
        assert!(
            matches!(&workspace.home.subject, Some(HomeSubject::Working(anchor)) if *anchor == first.owner)
        );
    }

    #[test]
    fn request_live_archive_stays_at_the_opening_observation() {
        let (sender, receiver) = mpsc::channel();
        let mut workspace = Workspace::new();
        workspace.source = WorkspaceSource::Archive;
        let request = pending_request(&session("fixture.archive", "first", "paused", None));
        workspace.open_request(&sender, request.clone(), RequestCaller::Home);
        workspace.refresh_after = Instant::now();
        assert!(!workspace.refresh_request_if_due(&sender, None));
        assert!(receiver.try_recv().is_err());
        workspace.finish_request_status(&request, Err("disconnected".into()));
        let detail = workspace.request_detail.as_ref().unwrap();
        assert_eq!(detail.status, RequestLiveStatus::Pending);
        assert!(!detail.coverage_incomplete);
    }

    #[test]
    fn request_handoff_uses_only_host_offers_for_the_open_occurrence() {
        let (sender, receiver) = mpsc::channel();
        let mut workspace = Workspace::new();
        let mut session = session("harness.codex.fixture", "checked-session", "paused", None);
        session.task_title = Some("Invoice rounding".into());
        let request = pending_request(&session);
        workspace.agents.update(catalog(vec![session]));
        workspace.open_request(&sender, request.clone(), RequestCaller::Home);
        press(&mut workspace, &sender, KeyCode::Char('l'));
        assert!(receiver.try_recv().is_err());
        workspace.request_handoff(&sender, RequestHandoff::Inspect);
        assert!(
            matches!(receiver.try_recv(), Ok(WorkspaceRequest::Work(WorkCommand::RequestActions(found))) if *found == request)
        );
        let actions = RequestActions {
            locate: true,
            copy_resume: true,
            launch_label: Some("Codex".into()),
        };
        let mut different = request.clone();
        different.revision += 1;
        workspace.finish(Ok(WorkspaceResponse::Work(WorkResult::RequestActions {
            request: Box::new(different),
            actions: actions.clone(),
        })));
        assert!(!workspace_text(&mut workspace, 60, 18).contains("locate terminal"));
        workspace.request_handoff(&sender, RequestHandoff::Inspect);
        assert!(receiver.try_recv().is_ok());
        workspace.finish(Ok(WorkspaceResponse::Work(WorkResult::RequestActions {
            request: Box::new(request.clone()),
            actions,
        })));
        let frame = workspace_text(&mut workspace, 60, 18);
        assert!(
            frame.contains("Open Invoice rounding in Codex") && frame.contains("l locate terminal")
        );
        press(&mut workspace, &sender, KeyCode::Char('l'));
        assert!(
            matches!(receiver.try_recv(), Ok(WorkspaceRequest::Work(WorkCommand::Locate(found))) if found == request)
        );
        workspace.finish(Err("pane cannot be verified".into()));
        assert!(workspace.request_detail.is_some());
        press(&mut workspace, &sender, KeyCode::Char('c'));
        assert!(
            matches!(receiver.try_recv(), Ok(WorkspaceRequest::Work(WorkCommand::WorkflowResume(found))) if found == request)
        );
        workspace.finish(Ok(WorkspaceResponse::Work(WorkResult::WorkflowResume(
            Box::new(crate::WorkflowResume {
                request,
                runtime: crate::ResumeRuntime::Codex,
            }),
        ))));
        assert!(workspace.view_io.clipboard.is_some());
        assert!(workspace.request_detail.is_some());
    }

    #[test]
    fn request_handoff_worker_opens_only_its_recorded_parent_and_returns() {
        let (sender, receiver) = mpsc::channel();
        let mut workspace = Workspace::new();
        let source = "harness.kiro.fixture";
        let parent = session(source, "parent", "running", None);
        let mut child = session(source, "child", "paused", Some("parent"));
        child.worker_id = Some("worker".into());
        let request = pending_request(&child);
        workspace
            .agents
            .update(catalog(vec![child, parent.clone()]));
        workspace.open_request(&sender, request.clone(), RequestCaller::Home);
        assert!(workspace_text(&mut workspace, 60, 18).contains("p parent session"));
        press(&mut workspace, &sender, KeyCode::Char('p'));
        assert!(
            matches!(receiver.try_recv(), Ok(WorkspaceRequest::History { selection: HistorySelection::Session(found, SessionView::Overview), .. }) if found == parent)
        );
        workspace.finish(Ok(WorkspaceResponse::History(session_history_page(&[
            "Parent overview",
        ]))));
        assert!(workspace_text(&mut workspace, 60, 18).contains("Parent overview"));
        press(&mut workspace, &sender, KeyCode::Esc);
        assert_eq!(workspace.request_detail.as_ref().unwrap().request, request);
        assert!(workspace_text(&mut workspace, 60, 18).contains("p parent session"));
    }

    #[test]
    fn request_detail_returns_to_the_exact_workflow_selection_without_marking_seen() {
        let (sender, receiver) = mpsc::channel();
        let mut workspace = Workspace::new();
        let mut session = session("harness.codex", "fixture-session", "paused", None);
        session.turn_id = Some("fixture-turn".into());
        let mut first = pending_request(&session);
        first.owner.turn.clone_from(&session.turn_id);
        first.command = Some("cargo test -p billing".into());
        let mut second = first.clone();
        second.event_id = "second-occurrence".into();
        second.command = Some("cargo test -p settlements".into());
        workspace.work = Some(Workbench::new(
            WorkResult::Workflow {
                items: vec![first.clone(), second.clone()],
                partial: false,
                deliveries: Vec::new(),
            },
            None,
        ));
        press(&mut workspace, &sender, KeyCode::Down);
        assert_eq!(workspace.action_unavailable(keymap::id::INSPECT), None);
        assert!(!workspace.run_action(&sender, keymap::id::INSPECT));
        assert!(workspace.work.is_none());
        assert_eq!(workspace.request_detail.as_ref().unwrap().request, second);
        assert!(workspace_text(&mut workspace, 60, 18).contains("cargo test -p settlements"));
        press(&mut workspace, &sender, KeyCode::Esc);
        press(&mut workspace, &sender, KeyCode::Enter);
        assert_eq!(workspace.request_detail.as_ref().unwrap().request, second);
        press(&mut workspace, &sender, KeyCode::Esc);
        press(&mut workspace, &sender, KeyCode::Up);
        press(&mut workspace, &sender, KeyCode::Enter);
        assert_eq!(workspace.request_detail.as_ref().unwrap().request, first);
        press(&mut workspace, &sender, KeyCode::Esc);
        assert!(
            receiver.try_recv().is_err(),
            "inspection must not write seen state"
        );
        press(&mut workspace, &sender, KeyCode::Char('r'));
        assert!(
            matches!(receiver.try_recv(), Ok(WorkspaceRequest::Work(WorkCommand::Seen(item))) if item == first)
        );
    }

    #[test]
    fn home_palette_and_pointer_open_the_exact_rendered_request() {
        use crossterm::event::{MouseButton, MouseEventKind};
        let (sender, receiver) = mpsc::channel();
        let click = MouseEventKind::Down(MouseButton::Left);
        let mut workspace = Workspace::new();
        workspace.source = WorkspaceSource::Archive;
        let mut row = session("harness.codex", "fixture-session", "paused", None);
        row.task_title = Some("Round invoice".into());
        let mut first = pending_request(&row);
        first.command = Some("cargo test -p billing".into());
        let mut second = first.clone();
        second.event_id = "fixture-other".into();
        second.timestamp += 1;
        second.command = Some("cargo test -p settlements".into());
        row.pending_requests = vec![first.clone(), second.clone()];
        workspace.agents.update(catalog(vec![row]));
        assert!(!workspace.run_action(&sender, keymap::id::GO_HOME));
        let screen = workspace_text(&mut workspace, 60, 18);
        assert!(screen.contains("Archive"));
        assert!(!mouse_at(
            &mut workspace,
            &sender,
            &screen,
            "Needs you",
            click
        ));
        assert!(mouse_at(
            &mut workspace,
            &sender,
            &screen,
            "Approve cargo test -p settlements",
            click
        ));
        assert_eq!(workspace.request_detail.as_ref().unwrap().request, second);
        assert!(receiver.try_recv().is_err());
        assert!(workspace_text(&mut workspace, 60, 18).contains("cargo test -p settlements"));
        assert!(!press(&mut workspace, &sender, KeyCode::Esc));
        assert_eq!(workspace.home_position(), 1);
        press(&mut workspace, &sender, KeyCode::Up);
        press(&mut workspace, &sender, KeyCode::Enter);
        assert_eq!(workspace.request_detail.as_ref().unwrap().request, first);
        press(&mut workspace, &sender, KeyCode::Esc);
        assert!(!workspace.run_action(&sender, keymap::id::GO_AGENTS));
        assert!(!workspace.home.active);
    }

    #[test]
    fn cockpit_clicks_follow_rendered_filters_and_task_rows() {
        use crossterm::event::{MouseButton, MouseEventKind};
        let (sender, receiver) = mpsc::channel();
        let click = MouseEventKind::Down(MouseButton::Left);
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let mut workspace = Workspace::new();
            let mut first = session("harness.codex", "first", "running", None);
            first.task_title = Some("Fix retry ordering".into());
            let mut target = session("harness.pi", "target", "completed", None);
            target.task_title = Some("Verify chart totals".into());
            workspace
                .agents
                .update(catalog(vec![first, target.clone()]));

            let screen = workspace_text(&mut workspace, width, height);
            assert!(
                mouse_at(&mut workspace, &sender, &screen, "Completed", click),
                "filter click missing at {width}x{height}:\n{screen}"
            );
            assert_eq!(workspace.agents.filter, Filter::Finished);
            let screen = workspace_text(&mut workspace, width, height);
            assert!(
                mouse_at(
                    &mut workspace,
                    &sender,
                    &screen,
                    "Verify chart totals",
                    click
                ),
                "row click missing at {width}x{height}:\n{screen}"
            );
            assert!(receiver.try_recv().is_err(), "a first click only selects");
            let screen = workspace_text(&mut workspace, width, height);
            assert!(mouse_at(
                &mut workspace,
                &sender,
                &screen,
                "Verify chart totals",
                click
            ));
            assert!(matches!(receiver.try_recv(), Ok(WorkspaceRequest::History {
                selection: HistorySelection::Session(row, SessionView::Overview), ..
            }) if row == target));
            workspace.finish(Ok(WorkspaceResponse::History(session_history_page(&[
                "Session overview",
            ]))));

            let screen = workspace_text(&mut workspace, width, height);
            assert!(mouse_at(&mut workspace, &sender, &screen, "Changes", click));
            assert!(matches!(receiver.try_recv(), Ok(WorkspaceRequest::History {
                selection: HistorySelection::Session(row, SessionView::Changes), ..
            }) if row == target));
            workspace.finish(Ok(WorkspaceResponse::History(session_history_page(&[
                "Changes",
            ]))));
            assert!(!press(&mut workspace, &sender, KeyCode::Char('2')));
            assert!(matches!(
                receiver.try_recv(),
                Ok(WorkspaceRequest::History {
                    selection: HistorySelection::All(WorkspaceView::Activity),
                    ..
                })
            ));
            workspace.finish(Ok(WorkspaceResponse::History(empty_history_page())));
            assert!(!press(&mut workspace, &sender, KeyCode::Char('1')));
            assert!(workspace.history.is_empty());
            assert_eq!(workspace.agents.current(), Some(&target));
        }
    }

    #[test]
    fn cockpit_search_click_focuses_the_filter_and_owns_typing() {
        use crossterm::event::{MouseButton, MouseEventKind};
        let (sender, _receiver) = mpsc::channel();
        let click = MouseEventKind::Down(MouseButton::Left);
        let mut workspace = Workspace::new();
        let mut row = session("harness.codex", "search-me", "completed", None);
        row.task_title = Some("Search target".into());
        workspace.agents.update(catalog(vec![row]));
        let screen = workspace_text(&mut workspace, 80, 24);
        assert!(
            mouse_at(&mut workspace, &sender, &screen, "Search", click),
            "rendered search control owns its click target:\n{screen}"
        );
        assert!(workspace.agents.editing);
        for ch in "target".chars() {
            assert!(!press(&mut workspace, &sender, KeyCode::Char(ch)));
        }
        assert_eq!(workspace.agents.search, "target");
        assert_eq!(workspace.agents.visible.len(), 1);
    }

    #[test]
    fn pending_workspace_navigation_shows_the_destination_loading_state() {
        use crossterm::event::{MouseButton, MouseEventKind};
        let (sender, receiver) = mpsc::channel();
        let click = MouseEventKind::Down(MouseButton::Left);
        let mut workspace = Workspace::new();
        workspace.agents.update(catalog(vec![session(
            "harness.codex",
            "first",
            "running",
            None,
        )]));
        let roster = workspace_text(&mut workspace, 120, 32);
        assert!(roster.contains("AGENTURM"), "{roster}");
        assert!(mouse_at(&mut workspace, &sender, &roster, "Inspect", click));
        let picker = workspace_text(&mut workspace, 120, 32);
        assert!(mouse_at(&mut workspace, &sender, &picker, "Traces", click));
        assert!(matches!(
            receiver.try_recv(),
            Ok(WorkspaceRequest::History {
                selection: HistorySelection::All(WorkspaceView::Traces),
                ..
            })
        ));
        // The click must visibly select Traces and show its loading panes
        // instead of leaving the roster in place for the whole read.
        let fresh = workspace_text(&mut workspace, 120, 32);
        assert!(!fresh.contains("AGENTURM"), "{fresh}");
        assert!(!fresh.contains("Needs attention"), "{fresh}");
        assert!(fresh.contains("Agenturm / Traces"), "{fresh}");
        assert!(!fresh.contains("Loading history"), "{fresh}");
        workspace.pending_since = Some(
            Instant::now() - crate::components::state::LOADING_DELAY - Duration::from_millis(10),
        );
        let pending = workspace_text(&mut workspace, 120, 32);
        assert!(pending.contains("Loading history"), "{pending}");
        assert!(
            !pending.contains("Waiting for recorded evidence"),
            "{pending}"
        );
    }

    #[test]
    fn roster_wheel_scrolls_without_selecting_and_modal_blocks_background_clicks() {
        use crossterm::event::{MouseButton, MouseEventKind};
        let (sender, receiver) = mpsc::channel();
        let mut workspace = Workspace::new();
        workspace.agents.update(catalog(
            (0..32)
                .map(|index| {
                    let mut row = session(
                        "harness.codex",
                        &format!("session-{index:02}"),
                        "running",
                        None,
                    );
                    row.task_title = Some(format!("Synthetic task {index:02}").into());
                    row
                })
                .collect(),
        ));
        let selected = session_key(workspace.agents.current().unwrap());
        let screen = workspace_text(&mut workspace, 80, 24);
        assert!(mouse_at(
            &mut workspace,
            &sender,
            &screen,
            "Synthetic task 00",
            MouseEventKind::ScrollDown
        ));
        let scrolled = workspace_text(&mut workspace, 80, 24);
        assert!(!scrolled.contains("Synthetic task 00"));
        assert_eq!(session_key(workspace.agents.current().unwrap()), selected);
        press(&mut workspace, &sender, KeyCode::Char('?'));
        workspace_text(&mut workspace, 80, 24);
        assert!(!mouse_at(
            &mut workspace,
            &sender,
            &screen,
            "2 Work log",
            MouseEventKind::Down(MouseButton::Left)
        ));
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn command_center_help_reveals_full_collection_status_and_project_without_moving_selection() {
        let (sender, _) = mpsc::channel();
        let mut workspace = Workspace::new();
        let mut row = session("harness.codex", "exact-selection", "completed", None);
        row.task_title = Some("Inspect collection".into());
        row.project_path = Some("/home/developer/a/long/workspace/agenturm".into());
        row.project_origin = Some(ProjectOrigin::NativeRecordedWorkspace);
        let mut page = catalog(vec![row.clone()]);
        page.notice = Some("2 source failures\nsource-a: permission denied\nDiscovery: 16/341 selected · 325 queued".into());
        workspace.agents.update(page);
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let before = workspace_text(&mut workspace, width, height);
            assert!(before.contains("2 source failures"), "{before}");
            assert!(
                !before.contains("325 queued"),
                "diagnostics should not crowd the roster"
            );
            press(&mut workspace, &sender, KeyCode::Char('?'));
            assert_eq!(workspace.help.lines().first().unwrap().text, "KEY ACTIONS");
            let help = workspace_text(&mut workspace, width, height);
            assert!(help.contains("N Recorded failures"), "{help}");
            assert!(help.contains("Prompt history"), "{help}");
            assert!(help.contains("permission denied"), "{help}");
            assert!(workspace.help.lines().iter().any(|line| {
                line.text
                    .contains("/home/developer/a/long/workspace/agenturm")
            }));
            press(&mut workspace, &sender, KeyCode::Esc);
            assert_eq!(workspace.agents.current(), Some(&row));
            assert_eq!(before, workspace_text(&mut workspace, width, height));
        }
    }

    #[test]
    fn command_center_show_more_is_an_exact_selectable_page_request() {
        let (sender, receiver) = mpsc::channel();
        let mut workspace = Workspace::new();
        let mut page = catalog(vec![session("harness.codex", "selected", "running", None)]);
        let cursor = SessionCursor {
            harness_id: "harness.codex".into(),
            session_id: "selected".into(),
            updated_at_unix_ns: 1,
            snapshot_id: 9.into(),
        };
        page.older = Some(cursor.clone());
        workspace.agents.update(page);
        press(&mut workspace, &sender, KeyCode::Down);
        assert!(workspace.agents.show_more_selected);
        press(&mut workspace, &sender, KeyCode::Enter);
        assert!(
            matches!(receiver.try_recv().unwrap(), WorkspaceRequest::Sessions(Some(actual)) if actual == cursor)
        );
    }

    #[test]
    fn command_center_empty_loading_unavailable_and_cached_error_are_distinct() {
        for (width, height) in [(160, 32), (120, 32), (80, 24), (60, 18)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            for (loaded, pending, message, expected) in [
                (false, true, None, "Loading session evidence"),
                (
                    false,
                    false,
                    Some("Receiver disconnected"),
                    "Session history unavailable",
                ),
                (true, false, None, "No sessions collected yet"),
            ] {
                let mut agents = AgentList::default();
                if loaded {
                    agents.update(catalog(vec![]));
                }
                terminal
                    .draw(|frame| draw_agents(frame, &mut agents, pending, message))
                    .unwrap();
                let text = terminal
                    .backend()
                    .buffer()
                    .content()
                    .iter()
                    .map(|c| c.symbol())
                    .collect::<String>();
                assert!(text.contains(expected), "{width}: {text}");
                assert!(
                    !text.contains("All 0") || loaded,
                    "unknown counts must not become zero"
                );
            }
            let mut agents = AgentList::default();
            agents.update(catalog(vec![session(
                "harness.codex",
                "retained-selection",
                "running",
                None,
            )]));
            terminal
                .draw(|frame| draw_agents(frame, &mut agents, false, Some("Receiver disconnected")))
                .unwrap();
            let text = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|c| c.symbol())
                .collect::<String>();
            assert!(text.contains("Codex session"));
            assert!(text.contains("Receiver disconnected"));
        }
    }
    #[test]
    fn command_center_help_points_at_the_shared_inventory_at_compact_sizes() {
        // The command center no longer owns a second help body: the shell's
        // scrollable reference is built from keymap::ACTIONS. A direct render
        // still shows a deterministic pointer instead of duplicating text.
        let inventory = keymap::help_sections(keymap::Context::CommandCenter, |_| true)
            .into_iter()
            .flat_map(|(heading, lines)| std::iter::once(heading.to_owned()).chain(lines))
            .collect::<Vec<_>>()
            .join("\n");
        for key in [
            "Ctrl+F",
            "Mark request seen",
            "Grouping",
            "Refresh now",
            "Saved tasks",
            "Workflow inbox",
            "Copy selected view",
            "Export selected view",
            "Quit",
            "Internal reviews",
            "Choose agent session",
            "Show Today",
            keymap::FAILED_RUNS_LABEL,
        ] {
            assert!(inventory.contains(key), "missing {key} in shared inventory");
        }
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let mut agents = AgentList {
                help: true,
                ..AgentList::default()
            };
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| draw_agents(frame, &mut agents, false, None))
                .unwrap();
            let text = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            assert!(
                text.contains("F1 / ? opens the scrollable cockpit reference"),
                "{width}: {text}"
            );
        }
    }

    fn ctrl(code: KeyCode) -> event::KeyEvent {
        event::KeyEvent::new(code, KeyModifiers::CONTROL)
    }

    #[test]
    fn ctrl_p_opens_the_searchable_palette_and_themes_stay_on_f2() {
        let mut workspace = Workspace::new();
        workspace.agents.update(catalog(vec![session(
            "harness.codex",
            "one",
            "running",
            None,
        )]));
        let (sender, requests) = mpsc::channel();
        assert!(!workspace.key(&sender, ctrl(KeyCode::Char('p'))));
        assert!(workspace.palette.is_open());
        assert_eq!(workspace.palette.kind(), Some(palette::Kind::Commands));
        assert!(
            workspace
                .palette
                .entries()
                .iter()
                .any(|entry| entry.key == keymap::id::THEMES)
        );
        assert!(
            workspace
                .palette
                .entries()
                .iter()
                .any(|entry| entry.key == keymap::id::SESSION_CHOOSER)
        );
        // Literal query characters stay in the search field.
        for ch in "them".chars() {
            assert!(!workspace.key(&sender, plain_key(ch)));
        }
        assert_eq!(workspace.palette.query(), "them");
        assert!(!workspace.key(
            &sender,
            event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)
        ));
        assert!(workspace.theme_request);
        assert!(!workspace.palette.is_open());
        assert!(requests.try_recv().is_err(), "palette navigation is local");
        // The old Ctrl+P appearance binding is gone; F2 still owns themes.
        assert!(!workspace.key(&sender, ctrl(KeyCode::Char('p'))));
        assert!(workspace.palette.is_open());
        assert!(!workspace.key(&sender, plain_code(KeyCode::Esc)));
        assert!(!workspace.palette.is_open());
    }

    #[test]
    fn colon_opens_commands_but_stays_literal_in_text_search() {
        let mut workspace = Workspace::new();
        workspace.agents.update(catalog(vec![session(
            "harness.codex",
            "one",
            "running",
            None,
        )]));
        let (sender, requests) = mpsc::channel();
        assert!(!workspace.key(&sender, plain_key(':')));
        assert!(workspace.palette.is_open());
        for ch in "theme".chars() {
            workspace.key(&sender, plain_key(ch));
        }
        assert_eq!(
            workspace.palette.selected().unwrap().key,
            keymap::id::THEMES
        );
        workspace.key(&sender, plain_code(KeyCode::Esc));
        assert!(!workspace.palette.is_open());

        workspace.agents.editing = true;
        workspace.agents.search = "codex".into();
        assert!(!workspace.key(&sender, plain_key(':')));
        assert!(!workspace.key(&sender, ctrl(KeyCode::Char('p'))));
        assert!(!workspace.palette.is_open());
        assert_eq!(workspace.agents.search, "codex:");
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn session_chooser_keeps_exact_identity_and_owns_escape() {
        let mut workspace = Workspace::new();
        let first = session("harness.codex", "first", "running", None);
        let mut second = session("harness.pi", "second", "completed", None);
        second.task_title = Some("Second review".into());
        workspace
            .agents
            .update(catalog(vec![first.clone(), second.clone()]));
        let (sender, requests) = mpsc::channel();
        let opened = workspace.run_action(&sender, keymap::id::SESSION_CHOOSER);
        assert!(!opened);
        assert_eq!(workspace.palette.kind(), Some(palette::Kind::Sessions));
        // F1 opens help over the chooser and returns to the frozen choices.
        assert!(!workspace.key(&sender, plain_code(KeyCode::F(1))));
        assert!(workspace.help.is_open());
        assert!(workspace.palette.is_open());
        assert!(!workspace.key(&sender, plain_code(KeyCode::Esc)));
        assert!(!workspace.help.is_open());
        assert!(workspace.palette.is_open());
        // Escape belongs to the chooser before the monitor or an enclosing form.
        assert!(!workspace.key(&sender, plain_code(KeyCode::Esc)));
        assert!(!workspace.palette.is_open());
        assert!(workspace.agents.session_scope.is_none());
        assert!(requests.try_recv().is_err());

        workspace.run_action(&sender, keymap::id::SESSION_CHOOSER);
        for ch in "pi".chars() {
            workspace.key(&sender, plain_key(ch));
        }
        workspace.key(
            &sender,
            event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        );
        assert_eq!(
            workspace.agents.session_scope,
            Some(("harness.pi".into(), "second".into()))
        );
        assert_eq!(workspace.agents.visible.len(), 1);
        assert_eq!(workspace.agents.current(), Some(&second));

        workspace.key(&sender, ctrl(KeyCode::Char('p')));
        workspace.run_action(&sender, keymap::id::SESSION_CHOOSER);
        workspace.palette.select_key("session|all");
        workspace.key(
            &sender,
            event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        );
        assert!(workspace.agents.session_scope.is_none());
        assert_eq!(workspace.agents.visible.len(), 2);
    }

    #[test]
    fn help_preserves_text_drafts_scroll_and_returns_to_the_same_control() {
        let mut workspace = Workspace::new();
        workspace.agents.update(catalog(vec![
            session("harness.codex", "first", "running", None),
            session("harness.codex", "selected", "completed", None),
        ]));
        let (sender, _requests) = mpsc::channel();
        assert!(!workspace.key(&sender, plain_key('/')));
        for ch in "a?[4".chars() {
            assert!(!workspace.key(&sender, plain_key(ch)));
        }
        assert_eq!(workspace.agents.search, "a?[4");
        let selected = workspace.agents.current().cloned();
        assert!(!workspace.key(&sender, plain_code(KeyCode::F(1))));
        assert!(workspace.help.is_open());
        assert_eq!(workspace.help.title(), "Command center");
        assert!(
            workspace
                .help
                .lines()
                .iter()
                .any(|line| line.text.contains("Operations (Rust)"))
        );
        assert!(!workspace.key(&sender, plain_code(KeyCode::Down)));
        assert!(workspace.help.scroll() <= 1);
        assert!(!workspace.key(&sender, plain_code(KeyCode::Esc)));
        assert!(!workspace.help.is_open());
        assert!(workspace.agents.editing, "help returns to the text control");
        assert_eq!(workspace.agents.search, "a?[4");
        assert_eq!(workspace.agents.current().cloned(), selected);
        // Literal question marks never open help while editing.
        assert!(!workspace.key(&sender, plain_key('?')));
        assert!(!workspace.help.is_open());
        assert_eq!(workspace.agents.search, "a?[4?");
        assert!(!workspace.key(&sender, plain_code(KeyCode::Esc)));
        // Outside text entry, `?` is the help shortcut.
        assert!(!workspace.key(&sender, plain_key('?')));
        assert!(workspace.help.is_open());
        assert!(!workspace.key(&sender, plain_key('?')));
        assert!(!workspace.help.is_open());
    }

    #[test]
    fn palette_marks_current_view_actions_unavailable_without_a_selection() {
        let mut workspace = Workspace::new();
        let (sender, _requests) = mpsc::channel();
        workspace.open_palette();
        let review = workspace
            .palette
            .entries()
            .iter()
            .find(|entry| entry.key == keymap::id::REVIEW)
            .expect("review action is always listed");
        assert!(!review.enabled);
        assert!(review.detail.contains("Select an exact session"));
        assert!(
            workspace
                .palette
                .entries()
                .iter()
                .any(|entry| entry.key == keymap::id::GO_OPERATIONS && entry.enabled)
        );
        assert!(
            workspace
                .palette
                .entries()
                .iter()
                .any(|entry| entry.key == keymap::id::GO_USAGE && entry.enabled)
        );
        workspace.palette.close();

        let selected = session("harness.codex", "selected", "completed", None);
        workspace.agents.update(catalog(vec![selected.clone()]));
        workspace.history.push(HistoryView::new(
            HistorySelection::Session(selected, SessionView::Overview),
            empty_history_page(),
        ));
        workspace.open_palette();
        let review = workspace
            .palette
            .entries()
            .iter()
            .find(|entry| entry.key == keymap::id::REVIEW)
            .expect("review action is always listed");
        assert!(review.enabled);
        assert!(!workspace.key(&sender, plain_code(KeyCode::Esc)));
    }

    #[test]
    fn refreshing_a_pane_keeps_its_scroll_and_reports_a_missing_identity() {
        let (sender, requests) = mpsc::channel();
        let mut workspace = Workspace::new();
        let page = |titles: &[&str]| {
            let mut page = empty_history_page();
            for title in titles {
                page.snapshot.panes.insert(
                    agenturm_kernel::ExtensionId::parse(title.to_ascii_lowercase()).unwrap(),
                    agenturm_kernel::PaneModel {
                        title: (*title).into(),
                        rows: (0..40)
                            .map(|index| MetricRow {
                                label: format!("Row {index}"),
                                value: index.to_string(),
                            })
                            .collect(),
                    },
                );
            }
            page
        };
        workspace.history.push(HistoryView::new(
            HistorySelection::All(WorkspaceView::Activity),
            page(&["Alpha", "Beta"]),
        ));
        workspace.history[0].page.ui.set_viewport(60, 18);
        workspace.history[0].page.ui.restore_view(Some("Beta"), 4);
        assert_eq!(workspace.history[0].page.ui.scroll, 4);
        assert!(!workspace.key(&sender, plain_key('R')));
        assert!(matches!(
            requests.try_recv(),
            Ok(WorkspaceRequest::History { .. })
        ));
        workspace.finish(Ok(WorkspaceResponse::History(page(&["Alpha", "Beta"]))));
        assert_eq!(workspace.history[0].page.ui.selected_title(), Some("Beta"));
        assert_eq!(workspace.history[0].page.ui.scroll, 4);

        workspace.key(&sender, plain_key('R'));
        let _ = requests.try_recv();
        workspace.finish(Ok(WorkspaceResponse::History(page(&["Alpha", "Gamma"]))));
        assert_eq!(workspace.history[0].page.ui.selected_title(), Some("Gamma"));
        assert!(
            workspace
                .message
                .as_deref()
                .is_some_and(|message| message.contains("Beta is no longer"))
        );
    }

    #[test]
    fn late_responses_for_a_closed_context_are_discarded() {
        let (sender, requests) = mpsc::channel();
        let mut workspace = Workspace::new();
        workspace.history.push(HistoryView::new(
            HistorySelection::All(WorkspaceView::Activity),
            empty_history_page(),
        ));
        workspace.key(&sender, plain_key('R'));
        let _ = requests.try_recv();
        assert!(workspace.pending.is_some());
        // Simulate the reader returning after the lane closed the view.
        workspace.generation = workspace.generation.wrapping_add(1);
        let mut next = empty_history_page();
        next.snapshot.panes.insert(
            agenturm_kernel::ExtensionId::parse("late").unwrap(),
            agenturm_kernel::PaneModel {
                title: "Late".into(),
                rows: Vec::new(),
            },
        );
        workspace.finish(Ok(WorkspaceResponse::History(next)));
        assert!(workspace.pending.is_none());
        assert!(
            workspace
                .message
                .as_deref()
                .is_some_and(|message| message.contains("Discarded a late response"))
        );
        assert_eq!(
            workspace.history[0].page.ui.selected_title(),
            None,
            "a superseded page must not replace the current view"
        );
    }

    #[test]
    fn ctrl_c_copies_public_evidence_but_keeps_interrupt_in_text_entry() {
        let mut workspace = Workspace::new();
        let mut page = empty_history_page();
        page.snapshot.panes.insert(
            agenturm_kernel::ExtensionId::parse("activity").unwrap(),
            agenturm_kernel::PaneModel {
                title: "Activity".into(),
                rows: vec![MetricRow {
                    label: "Event".into(),
                    value: "recorded".into(),
                }],
            },
        );
        workspace.history.push(HistoryView::new(
            HistorySelection::All(WorkspaceView::Activity),
            page,
        ));
        let (sender, _requests) = mpsc::channel();
        assert!(!workspace.key(&sender, ctrl(KeyCode::Char('c'))));
        assert!(
            workspace.view_io.clipboard.is_some(),
            "public evidence focus copies"
        );
        let _ = workspace.view_io.clipboard.take();

        workspace.history.clear();
        workspace.agents.update(catalog(vec![session(
            "harness.codex",
            "selected",
            "running",
            None,
        )]));
        workspace.key(&sender, plain_key('/'));
        assert!(workspace.key(&sender, ctrl(KeyCode::Char('c'))));
    }

    #[test]
    fn today_and_session_scope_survive_refresh_without_moving_identity() {
        let mut workspace = Workspace::new();
        let mut active = session("harness.codex", "active", "running", None);
        active.updated_at_unix_ns = 10;
        let old = session("harness.pi", "old", "completed", None);
        workspace
            .agents
            .update(catalog_at(vec![old.clone(), active.clone()], 10));
        let (sender, _requests) = mpsc::channel();
        workspace.run_action(&sender, keymap::id::SCOPE_TODAY);
        assert_eq!(workspace.agents.time_scope, TimeScope::Today);
        assert_eq!(workspace.agents.visible.len(), 1);
        assert_eq!(workspace.agents.current(), Some(&active));
        workspace.run_action(
            &sender,
            &format!("session|{}|{}", active.harness_id, active.session_id),
        );
        assert_eq!(workspace.agents.session_scope, Some(session_key(&active)));
        workspace
            .agents
            .update(catalog_at(vec![active.clone(), old], 10));
        assert_eq!(workspace.agents.time_scope, TimeScope::Today);
        assert_eq!(workspace.agents.session_scope, Some(session_key(&active)));
        assert_eq!(workspace.agents.current(), Some(&active));
        workspace.run_action(&sender, keymap::id::SCOPE_HISTORY);
        assert_eq!(workspace.agents.time_scope, TimeScope::History);
        assert_eq!(
            workspace.agents.visible.len(),
            1,
            "History does not clear the independent session scope"
        );
        workspace.run_action(&sender, "session|all");
        assert_eq!(workspace.agents.visible.len(), 2);
    }

    #[test]
    fn help_from_a_compact_chooser_and_export_form_returns_with_state_intact() {
        let mut workspace = Workspace::new();
        let session = session("harness.codex", "selected", "completed", None);
        let turn = RecordedTurn {
            harness_id: session.harness_id.clone(),
            session_id: session.session_id.clone(),
            turn_id: "turn-a".into(),
            worker_id: None,
            snapshot_id: 9.into(),
            observed_at_unix_ns: 0,
            lifecycle: None,
        };
        let mut page = empty_history_page();
        page.snapshot.history_snapshot_id = turn.snapshot_id;
        page.turns = vec![turn];
        page.snapshot.panes.insert(
            agenturm_kernel::ExtensionId::parse("activity").unwrap(),
            agenturm_kernel::PaneModel {
                title: "Activity".into(),
                rows: vec![MetricRow {
                    label: "Event".into(),
                    value: "recorded".into(),
                }],
            },
        );
        workspace.history.push(HistoryView::new(
            HistorySelection::Session(session, SessionView::Overview),
            page,
        ));
        let (sender, _requests) = mpsc::channel();
        assert!(!workspace.key(&sender, plain_key('T')));
        assert!(workspace.history[0].page.turn_picker.is_some());
        assert!(!workspace.key(&sender, plain_code(KeyCode::F(1))));
        assert!(workspace.help.is_open());
        assert!(!workspace.key(&sender, plain_code(KeyCode::Esc)));
        assert!(!workspace.help.is_open());
        assert!(
            workspace.history[0].page.turn_picker.is_some(),
            "help returns to the compact chooser"
        );
        assert!(!workspace.key(&sender, plain_code(KeyCode::Esc)));
        assert!(workspace.history[0].page.turn_picker.is_none());

        // Export form drafts also survive help.
        assert!(!workspace.key(&sender, plain_key('x')));
        assert!(workspace.view_io.form.is_some());
        for ch in ['a', '?', '[', '4'] {
            assert!(!workspace.key(&sender, plain_key(ch)));
        }
        assert!(workspace.view_io.form.is_some());
        assert!(!workspace.key(&sender, plain_code(KeyCode::F(1))));
        assert!(workspace.help.is_open());
        assert!(!workspace.key(&sender, plain_code(KeyCode::Esc)));
        assert!(!workspace.help.is_open());
        assert!(
            workspace.view_io.form.is_some(),
            "help returns to the export form with its draft"
        );
        assert!(!workspace.key(&sender, plain_code(KeyCode::Esc)));
        assert!(workspace.view_io.form.is_none());
    }

    #[test]
    fn palette_runs_a_clipped_destination_and_reports_it_in_help() {
        let mut workspace = Workspace::new();
        workspace.agents.update(catalog(vec![session(
            "harness.codex",
            "selected",
            "completed",
            None,
        )]));
        let (sender, requests) = mpsc::channel();
        assert!(!workspace.key(&sender, ctrl(KeyCode::Char('p'))));
        for ch in "operations".chars() {
            workspace.key(&sender, plain_key(ch));
        }
        workspace.key(
            &sender,
            event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        );
        assert!(matches!(
            requests.try_recv(),
            Ok(WorkspaceRequest::History {
                selection: HistorySelection::All(WorkspaceView::Operations),
                before: None,
                ..
            })
        ));
        workspace.pending = None;
        workspace.history.clear();
        workspace.open_help();
        let rendered: Vec<_> = workspace
            .help
            .lines()
            .iter()
            .map(|line| line.text.as_str())
            .collect();
        for expected in [
            "Home",
            "1",
            "All agents",
            "7",
            "Findings",
            "9",
            "Operations (Rust)",
            "U",
            "Usage (Rust)",
            "Ctrl+P",
            "F2",
        ] {
            assert!(
                rendered.iter().any(|line| line.contains(expected)),
                "help is missing {expected}: {rendered:?}"
            );
        }
    }

    #[test]
    fn palette_help_and_theme_overlays_stay_usable_at_the_floor() {
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let mut workspace = Workspace::new();
            workspace.agents.update(catalog(vec![session(
                "harness.codex",
                "selected",
                "running",
                None,
            )]));
            workspace.open_palette();
            workspace.open_help();
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| draw_workspace(frame, &mut workspace))
                .unwrap();
            let text: String = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            assert!(text.contains("Help · Command palette"), "{width}: {text}");
            assert!(text.contains("F1 or ? close help"), "{width}: {text}");

            workspace.help.close();
            workspace.open_palette();
            terminal
                .draw(|frame| draw_workspace(frame, &mut workspace))
                .unwrap();
            let text: String = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            assert!(text.contains("Command palette"), "{width}: {text}");
            assert!(text.contains("Esc cancel"), "{width}: {text}");
        }
    }
    pub(super) fn pending_request(owner: &RecordedSession) -> RequestEntry {
        RequestEntry {
            owner: WorkAnchor::from(owner),
            command: None,
            kind: None,
            event_id: "approval".into(),
            revision: 1,
            timestamp: 1,
            reason: "approval".into(),
            seen: false,
            proof: RequestProof {
                snapshot_id: owner.snapshot_id,
                history_identity: owner.history_identity.clone(),
            },
        }
    }

    #[test]
    fn today_uses_only_the_recorded_date_even_for_old_requests_and_reviewed_work() {
        let day = 1_700_000_000_000_000_000;
        let mut rows = vec![
            session("fixture", "old-running", "running", None),
            session("fixture", "old-open", "waiting", None),
            session("fixture", "new-reviewed", "completed", None),
            session("fixture", "new-failure", "failed", None),
            session("fixture", "future", "running", None),
        ];
        let open = pending_request(&rows[1]);
        rows[1].pending_requests.push(open);
        rows[2].reviewed = true;
        for (row, at) in
            rows.iter_mut()
                .zip([day - 1, day - 1, day, day + 1, day + 86_400_000_000_000])
        {
            row.updated_at_unix_ns = at;
        }
        let mut agents = AgentList {
            time_scope: TimeScope::Today,
            ..AgentList::default()
        };
        agents.update(catalog_at(rows, day));
        let ids = |agents: &AgentList| {
            agents
                .visible
                .iter()
                .map(|v| {
                    agents.catalog.as_ref().unwrap().sessions[v.index]
                        .session_id
                        .clone()
                })
                .collect::<BTreeSet<_>>()
        };
        assert_eq!(
            ids(&agents),
            BTreeSet::from(["new-reviewed".to_owned(), "new-failure".to_owned()])
        );
        agents.time_scope = TimeScope::History;
        agents.filter = Filter::Attention;
        agents.apply_filters(None);
        assert_eq!(
            ids(&agents),
            BTreeSet::from(["old-open".to_owned(), "new-failure".to_owned()])
        );
    }

    #[test]
    fn errors_and_subtree_scopes_publish_unsupported_relationships_and_keep_identity() {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64;
        let mut root = session("harness.codex", "root", "running", None);
        root.updated_at_unix_ns = now;
        let mut child = session("harness.codex", "child", "running", Some("root"));
        child.updated_at_unix_ns = now;
        let grandchild = session("harness.codex", "grandchild", "completed", Some("child"));
        let mut forked = session("harness.codex", "forked", "completed", Some("root"));
        forked.relationship_kind = Some(RelationshipKind::Forked);
        let mut cross_source = session("harness.pi", "cross-source", "failed", Some("root"));
        cross_source.relationship_kind = Some(RelationshipKind::Delegated);
        let mut orphan = session("harness.codex", "orphan", "completed", Some("missing"));
        orphan.relationship_kind = Some(RelationshipKind::Delegated);
        let failed = session("harness.pi", "failed", "failed", None);
        let mut workspace = Workspace::new();
        workspace.agents.update(catalog(vec![
            root.clone(),
            child.clone(),
            grandchild.clone(),
            forked,
            cross_source,
            orphan,
            failed.clone(),
        ]));
        let (sender, _requests) = mpsc::channel();
        workspace.run_action(
            &sender,
            &format!("session|{}|{}", root.harness_id, root.session_id),
        );
        assert_eq!(workspace.agents.visible.len(), 1);
        workspace.run_action(&sender, keymap::id::SESSION_SUBTREE);
        // Scoped subtree includes delegated evidence while its tree nodes begin
        // folded; expanding each parent reveals every confirmed descendant.
        let root_position = workspace
            .agents
            .visible
            .iter()
            .position(|item| {
                workspace.agents.catalog.as_ref().unwrap().sessions[item.index].session_id == "root"
            })
            .unwrap();
        workspace.agents.selection.select(Some(root_position));
        workspace.agents.expand(true);
        let child_position = workspace
            .agents
            .visible
            .iter()
            .position(|item| {
                workspace.agents.catalog.as_ref().unwrap().sessions[item.index].session_id
                    == "child"
            })
            .unwrap();
        workspace.agents.selection.select(Some(child_position));
        workspace.agents.expand(true);
        let visible = workspace
            .agents
            .visible
            .iter()
            .map(|item| {
                let row = &workspace.agents.catalog.as_ref().unwrap().sessions[item.index];
                row.session_id.as_str()
            })
            .collect::<Vec<_>>();
        assert_eq!(visible, ["root", "child", "grandchild"]);
        assert_eq!(workspace.agents.subtree_unsupported, 2);
        assert_eq!(workspace.agents.subtree_outside_page, 1);
        let message = workspace.message.clone().unwrap();
        assert!(message.contains("2 unconfirmed relationships excluded"));
        assert!(message.contains("1 delegated parent outside this page"));

        // Exact identity survives a subtree refresh with a title change.
        let position = workspace
            .agents
            .visible
            .iter()
            .position(|item| {
                workspace.agents.catalog.as_ref().unwrap().sessions[item.index].session_id
                    == "child"
            })
            .unwrap();
        workspace.agents.selection.select(Some(position));
        let mut renamed = child.clone();
        renamed.task_title = Some("Renamed child".into());
        workspace.agents.update(catalog_at(
            vec![
                root.clone(),
                renamed.clone(),
                grandchild.clone(),
                failed.clone(),
            ],
            u64::MAX,
        ));
        assert_eq!(workspace.agents.current(), Some(&renamed));
        assert!(!workspace.agents.lost_selection);

        // Failed/interrupted runs is an independent facet over recorded run states.
        workspace.agents.session_scope = None;
        workspace.agents.subtree_scope = false;
        workspace.agents.apply_filters(Some(&session_key(&failed)));
        workspace.run_action(&sender, keymap::id::FAILED_RUNS);
        assert!(workspace.agents.failed_runs_only);
        assert_eq!(workspace.agents.current(), Some(&failed));
        assert!(
            workspace
                .agents
                .visible
                .iter()
                .filter_map(|item| workspace
                    .agents
                    .catalog
                    .as_ref()
                    .map(|c| &c.sessions[item.index]))
                .all(failed_or_interrupted_run)
        );
        workspace.run_action(&sender, keymap::id::FAILED_RUNS);
        assert!(!workspace.agents.failed_runs_only);
        assert_eq!(workspace.agents.current(), Some(&failed));
    }

    #[test]
    fn session_chooser_searches_worker_identity_and_stays_usable_at_the_floor() {
        let private_session = "b47a20e9-408a-403a-a897-e223c73d823d";
        let mut first = session("harness.codex", private_session, "running", None);
        first.task_title = Some("Payments API".into());
        first.project_path = Some("/work/payments-api".into());
        first.project_origin = Some(ProjectOrigin::OperatorTaskWorkspace);
        first.worker_id = Some("worker-9f2a".into());
        let mut second = session("harness.claude", "session-b", "completed", None);
        second.task_title = Some("Payments API".into());
        second.project_path = Some("/work/payments-api".into());
        second.project_origin = Some(ProjectOrigin::NativeRecordedWorkspace);
        second.worker_id = Some("worker-other".into());
        let mut workspace = Workspace::new();
        workspace
            .agents
            .update(catalog(vec![first.clone(), second.clone()]));
        let (sender, _requests) = mpsc::channel();
        assert!(!workspace.key(&sender, ctrl(KeyCode::Char('p'))));
        for ch in "choose agent session".chars() {
            press(&mut workspace, &sender, KeyCode::Char(ch));
        }
        assert!(!press(&mut workspace, &sender, KeyCode::Enter));
        assert_eq!(workspace.palette.kind(), Some(palette::Kind::Sessions));
        for ch in "claude".chars() {
            press(&mut workspace, &sender, KeyCode::Char(ch));
        }
        assert_eq!(
            workspace.palette.selected().map(|entry| entry.key.clone()),
            Some(session_choice_key(&second))
        );
        workspace.key(&sender, ctrl(KeyCode::Char('a')));
        for ch in "worker-9f2a".chars() {
            press(&mut workspace, &sender, KeyCode::Char(ch));
        }
        assert_eq!(
            workspace.palette.selected().map(|entry| entry.key.clone()),
            Some(session_choice_key(&first))
        );
        workspace.key(&sender, ctrl(KeyCode::Char('a')));
        for ch in private_session.chars() {
            press(&mut workspace, &sender, KeyCode::Char(ch));
        }
        assert_eq!(
            workspace.palette.selected().unwrap().key,
            session_choice_key(&first)
        );
        let mut terminal = Terminal::new(TestBackend::new(60, 18)).unwrap();
        terminal
            .draw(|frame| draw_workspace(frame, &mut workspace))
            .unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("Choose agent session"), "{text}");
        assert!(text.contains("Payments API"), "{text}");
        assert!(text.contains("[private reference]"), "{text}");
        for private in [private_session, "worker-9f2a", "harness.codex"] {
            assert!(!text.contains(private), "{text}");
        }
        assert!(!press(&mut workspace, &sender, KeyCode::Enter));
        assert_eq!(workspace.agents.session_scope, Some(session_key(&first)));
        assert_eq!(workspace.agents.current(), Some(&first));

        // An empty result stays open and clear/cancel work at 60x18.
        assert!(!workspace.key(&sender, ctrl(KeyCode::Char('p'))));
        for ch in "choose agent session".chars() {
            press(&mut workspace, &sender, KeyCode::Char(ch));
        }
        press(&mut workspace, &sender, KeyCode::Enter);
        for ch in "zzzz".chars() {
            press(&mut workspace, &sender, KeyCode::Char(ch));
        }
        assert!(workspace.palette.is_open());
        terminal
            .draw(|frame| draw_workspace(frame, &mut workspace))
            .unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("No matches"), "{text}");
        workspace.key(&sender, ctrl(KeyCode::Char('a')));
        assert!(workspace.palette.query().is_empty());
        assert!(!press(&mut workspace, &sender, KeyCode::Esc));
        assert!(!workspace.palette.is_open());
        assert_eq!(workspace.agents.session_scope, Some(session_key(&first)));
    }

    #[test]
    fn session_info_primary_tabs_and_specialists_via_inspect_picker() {
        let row = session("harness.codex", "selected", "completed", None);
        let mut workspace = Workspace::new();
        workspace.agents.update(catalog(vec![row.clone()]));
        let (sender, requests) = mpsc::channel();
        let page = session_history_page(&["Session overview"]);
        workspace.history.push(HistoryView::new(
            HistorySelection::Session(row.clone(), SessionView::Overview),
            page,
        ));
        let screen = workspace_text(&mut workspace, 120, 36);
        for expected in ["Overview", "Prompts", "Changes", "Activity", "Usage"] {
            assert!(screen.contains(expected), "missing {expected}: {screen}");
        }
        let early: String = screen.lines().take(8).collect::<Vec<_>>().join("\n");
        for specialist in ["Details", "MCP", "Tools", "Permissions"] {
            assert!(
                !early.contains(specialist),
                "{specialist} in primary strip:\n{early}"
            );
        }
        // Inspect picker keeps specialists reachable with exact session scope.
        assert!(!press(&mut workspace, &sender, KeyCode::Char('I')));
        let picker = workspace_text(&mut workspace, 120, 36);
        for expected in [
            "Details",
            "MCP",
            "Operations",
            "Permissions",
            "Review",
            "Metrics",
            "Traces",
        ] {
            assert!(
                picker.contains(expected),
                "picker missing {expected}: {picker}"
            );
        }
        for ch in "details".chars() {
            assert!(!press(&mut workspace, &sender, KeyCode::Char(ch)));
        }
        assert!(!press(&mut workspace, &sender, KeyCode::Enter));
        assert!(matches!(
            requests.try_recv(),
            Ok(WorkspaceRequest::History {
                selection: HistorySelection::Session(selected, SessionView::Details),
                ..
            }) if selected.session_id == row.session_id
        ));
        // `c` opens Changes from the selected run in one key.
        let mut workspace = Workspace::new();
        workspace.agents.update(catalog(vec![row.clone()]));
        workspace.history.push(HistoryView::new(
            HistorySelection::Session(row, SessionView::Overview),
            session_history_page(&["Session overview"]),
        ));
        let (sender, requests) = mpsc::channel();
        assert!(!press(&mut workspace, &sender, KeyCode::Char('c')));
        assert!(matches!(
            requests.try_recv(),
            Ok(WorkspaceRequest::History {
                selection: HistorySelection::Session(_, SessionView::Changes),
                ..
            })
        ));
    }

    #[test]
    fn session_info_details_has_no_repeated_title_and_references_toggle_round_trip() {
        let row = session("harness.codex", "selected", "completed", None);
        let mut workspace = Workspace::new();
        workspace.agents.update(catalog(vec![row.clone()]));
        let mut page = session_history_page(&["Session details"]);
        let references = vec![MetricRow {
            label: "Source".into(),
            value: "harness.codex.selected".into(),
        }];
        page.features.session_references = Some(references);
        workspace.history.push(HistoryView::new(
            HistorySelection::Session(row, SessionView::Details),
            page,
        ));
        let (sender, _requests) = mpsc::channel();
        let details = workspace_text(&mut workspace, 120, 36);
        assert!(details.contains("Session details field"), "{details}");
        assert!(
            details
                .lines()
                .all(|line| !line.trim_start().starts_with("Session details ")),
            "inner pane repeated the section title:\n{details}"
        );
        assert!(details.contains("Session details value"), "{details}");
        assert!(!press(&mut workspace, &sender, KeyCode::Char('#')));
        let refs = workspace_text(&mut workspace, 120, 36);
        assert!(refs.contains("harness.codex.selected"), "{refs}");
        assert!(!refs.contains("Session details field"), "{refs}");
        assert!(!press(&mut workspace, &sender, KeyCode::Char('#')));
        let back = workspace_text(&mut workspace, 120, 36);
        assert!(back.contains("Session details field"), "{back}");
        assert!(!back.contains("harness.codex.selected"), "{back}");
    }

    #[test]
    fn inspector_sections_navigate_enter_and_return_with_the_same_roster_state() {
        let mut selected = session("harness.codex", "selected", "running", None);
        selected.updated_at_unix_ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64;
        let mut workspace = Workspace::new();
        workspace.agents.update(catalog(vec![
            session("harness.pi", "other", "completed", None),
            selected.clone(),
        ]));
        workspace.agents.display_offset = 0;
        workspace.agents.filter = Filter::Active;
        workspace
            .agents
            .apply_filters(Some(&session_key(&selected)));
        let (sender, requests) = mpsc::channel();
        assert!(!press(&mut workspace, &sender, KeyCode::Enter));
        assert!(matches!(
            requests.try_recv(),
            Ok(WorkspaceRequest::History {
                selection: HistorySelection::Session(_, SessionView::Overview),
                ..
            })
        ));
        workspace.finish(Ok(WorkspaceResponse::History(session_history_page(&[
            "Session overview",
            "Session details",
        ]))));
        assert_eq!(workspace.inspector_tab(), inspector::Tab::Overview);

        let mut terminal = Terminal::new(TestBackend::new(60, 18)).unwrap();
        terminal
            .draw(|frame| draw_workspace(frame, &mut workspace))
            .unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        for expected in [
            "Overview",
            "Prompts",
            "Changes",
            "Activity",
            "Usage",
            "Codex session",
        ] {
            assert!(text.contains(expected), "missing {expected}: {text}");
        }

        // Choosing Prompts opens the list and leaves the section controls active.
        assert!(!press(&mut workspace, &sender, KeyCode::Right));
        assert_eq!(workspace.inspector_tab(), inspector::Tab::Prompts);
        assert_eq!(workspace.focus(), keymap::Focus::PromptNavigator);
        assert!(
            matches!(requests.try_recv(), Ok(WorkspaceRequest::Work(WorkCommand::Prompts(owner))) if owner.session == "selected")
        );
        workspace.finish(Ok(WorkspaceResponse::Work(WorkResult::Prompts(Vec::new()))));
        assert!(workspace.prompt_nav.is_some());
        assert!(!press(&mut workspace, &sender, KeyCode::Tab));
        assert!(workspace.prompt_nav.is_none());
        assert!(matches!(
            requests.try_recv(),
            Ok(WorkspaceRequest::History {
                selection: HistorySelection::Session(_, SessionView::Changes),
                ..
            })
        ));
        workspace.finish(Ok(WorkspaceResponse::History(session_history_page(&[
            "Changes",
        ]))));
        assert_eq!(workspace.inspector_tab(), inspector::Tab::Changes);
        terminal
            .draw(|frame| draw_workspace(frame, &mut workspace))
            .unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("Changes value"), "{text}");

        assert!(!press(&mut workspace, &sender, KeyCode::Enter));
        // The existing Ctrl+Arrow shortcuts also switch sections directly.
        for (mode, title) in [
            (SessionView::Activity, "Work log"),
            (SessionView::Usage, "Usage"),
            (SessionView::Overview, "Session overview"),
        ] {
            assert!(!workspace.key(&sender, ctrl(KeyCode::Right)));
            assert!(matches!(requests.try_recv(), Ok(WorkspaceRequest::History {
                selection: HistorySelection::Session(row, selected), ..
            }) if row.session_id == "selected" && selected == mode));
            workspace.finish(Ok(WorkspaceResponse::History(session_history_page(&[
                title,
            ]))));
            assert_eq!(workspace.history.len(), 1);
        }
        assert_eq!(workspace.inspector_tab(), inspector::Tab::Overview);
        assert!(!press(&mut workspace, &sender, KeyCode::Esc));
        assert!(workspace.history.is_empty());
        assert_eq!(workspace.agents.current(), Some(&selected));
        assert_eq!(workspace.agents.filter, Filter::Active);
        assert_eq!(workspace.agents.current(), Some(&selected));
        assert_eq!(workspace.agents.display_offset, 0);
    }

    #[test]
    fn unnamed_sessions_render_human_context_never_a_name_unavailable_label() {
        let mut unnamed = session("harness.codex", "unnamed", "running", None);
        unnamed.project_path = Some("/work/payments-api".into());
        unnamed.project_origin = Some(ProjectOrigin::NativeRecordedWorkspace);
        unnamed.worker_id = Some("w-1".into());
        unnamed.native_context = Some(Box::new(NativeSessionContext {
            last_activity: Some("Checking budget race".into()),
            ..NativeSessionContext::default()
        }));
        let mut nickname_only = session("harness.claude", "nickname", "running", None);
        nickname_only.native_context = Some(Box::new(NativeSessionContext {
            agent_name: Some("payments-helper".into()),
            ..NativeSessionContext::default()
        }));
        nickname_only.project_path = Some("/work/agenturm".into());
        nickname_only.project_origin = Some(ProjectOrigin::NativeRecordedWorkspace);
        let mut agents = AgentList::default();
        agents.update(catalog(vec![unnamed, nickname_only]));
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| draw_agents(frame, &mut agents, false, None))
                .unwrap();
            let text: String = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            assert!(
                text.contains("Codex worker · payments-api"),
                "{width}: {text}"
            );
            // One line per task: the recorded action stays in the detail pane.
            assert!(
                !text.contains("Last: Checking budget race"),
                "{width}: {text}"
            );
            assert!(!text.contains("w-1"), "{width}: {text}");
            assert!(text.contains("payments-helper"), "{width}: {text}");
            assert!(!text.contains("Name unavailable"), "{width}: {text}");
        }
    }

    fn review_page() -> HistoryPage {
        let id = agenturm_kernel::ExtensionId::parse("app.session-review").unwrap();
        let mut page = session_history_page(&[]);
        page.history_identity = Some("review-history".into());
        page.snapshot.history_snapshot_id = 9.into();
        page.snapshot.panes.insert(
            id.clone(),
            agenturm_kernel::PaneModel {
                title: "Review".into(),
                rows: vec![MetricRow {
                    label: "Checks".into(),
                    value: "1 passed".into(),
                }],
            },
        );
        page.initial_pane = Some(id.clone());
        page.review_pane = Some(id);
        page
    }

    #[test]
    fn review_copy_export_and_save_use_the_exact_anchor_and_keep_review_selected() {
        let row = session("harness.codex", "review-me", "completed", None);
        let mut workspace = Workspace::new();
        workspace.history.push(HistoryView::new(
            HistorySelection::Session(row.clone(), SessionView::Review),
            review_page(),
        ));
        let (sender, requests) = mpsc::channel();
        assert!(!workspace.run_action(&sender, keymap::id::COPY));
        let WorkspaceRequest::Work(WorkCommand::ReviewReceipt(request)) =
            requests.try_recv().unwrap()
        else {
            panic!("expected review receipt copy")
        };
        assert_eq!(request.query.anchor.source, "harness.codex");
        assert_eq!(request.query.anchor.session, "review-me");
        assert_eq!(request.format, crate::workbench::ReviewFormat::Text);
        assert!(request.directory.is_none());
        assert!(matches!(
            workspace.history.last().map(|view| &view.selection),
            Some(HistorySelection::Session(_, SessionView::Review))
        ));

        workspace.finish(Ok(WorkspaceResponse::Work(WorkResult::ReviewDocument {
            title: "Review receipt".into(),
            text: "review receipt body".into(),
            scope: "harness.codex / review-me".into(),
        })));
        assert!(workspace.view_io.clipboard.is_some());
        assert!(
            workspace
                .message
                .as_deref()
                .unwrap_or_default()
                .contains("cop")
        );
        assert!(matches!(
            workspace.history.last().map(|view| &view.selection),
            Some(HistorySelection::Session(_, SessionView::Review))
        ));

        assert!(!press(&mut workspace, &sender, KeyCode::Char('x')));
        let form = workspace.view_io.review_form.as_ref().unwrap();
        assert_eq!(form.query.anchor.session, "review-me");
        for ch in "/tmp/review-export".chars() {
            press(&mut workspace, &sender, KeyCode::Char(ch));
        }
        assert!(!press(&mut workspace, &sender, KeyCode::Enter));
        let WorkspaceRequest::Work(WorkCommand::ReviewReceipt(request)) =
            requests.try_recv().unwrap()
        else {
            panic!("expected review receipt export")
        };
        assert_eq!(
            request.directory.as_deref(),
            Some("/tmp/review-export"),
            "exact destination is carried"
        );
        workspace.finish(Err("Cannot export review receipt: AlreadyExists".into()));
        assert!(
            workspace.view_io.review_form.is_some(),
            "a collision keeps the destination form open"
        );
        assert!(!press(&mut workspace, &sender, KeyCode::Enter));
        let _retry = requests
            .try_recv()
            .expect("the form retries the same directory");
        workspace.finish(Ok(WorkspaceResponse::Work(WorkResult::ReviewDocument {
            title: "Review receipt".into(),
            text: "receipt".into(),
            scope: "harness.codex / review-me / exported".into(),
        })));
        assert!(workspace.view_io.review_form.is_none());

        assert!(!workspace.run_action(&sender, keymap::id::REVIEW_SAVE_TASK));
        assert!(matches!(
            requests.try_recv(),
            Ok(WorkspaceRequest::Work(WorkCommand::DraftReviewTask { anchor, .. }))
                if anchor.session == "review-me"
        ));
        assert!(!press(&mut workspace, &sender, KeyCode::Char('g')));
        assert!(
            workspace
                .message
                .as_deref()
                .unwrap_or_default()
                .contains("workspace mapping")
        );
        assert!(matches!(
            workspace.history.last().map(|view| &view.selection),
            Some(HistorySelection::Session(_, SessionView::Review))
        ));
    }

    #[test]
    fn review_control_order_is_deterministic_and_escape_returns_to_review() {
        let row = session("harness.codex", "controls", "completed", None);
        let mut workspace = Workspace::new();
        let mut page = review_page();
        page.snapshot.observations_truncated = true;
        page.features.continuation = Some(Box::new(ObservationPosition {
            observed_at_unix_ns: 7,
            harness_id: "harness.codex".into(),
            event_id: "prior-page".into(),
            revision: 0,
            snapshot_id: row.snapshot_id,
        }));
        workspace.history.push(HistoryView::new(
            HistorySelection::Session(row, SessionView::Review),
            page,
        ));
        let (sender, requests) = mpsc::channel();
        assert!(!press(&mut workspace, &sender, KeyCode::Tab));
        assert_eq!(
            workspace.history.last().unwrap().page.review_control,
            Some(0)
        );
        assert!(!press(&mut workspace, &sender, KeyCode::Tab));
        assert_eq!(
            workspace.history.last().unwrap().page.review_control,
            Some(1)
        );
        assert!(!press(&mut workspace, &sender, KeyCode::BackTab));
        assert_eq!(
            workspace.history.last().unwrap().page.review_control,
            Some(0)
        );
        assert!(!press(&mut workspace, &sender, KeyCode::Enter));
        let request = match requests.try_recv() {
            Ok(request) => request,
            Err(error) => panic!("review control sent no request: {error}"),
        };
        match request {
            WorkspaceRequest::History { selection, .. } => assert!(matches!(
                selection,
                HistorySelection::Session(_, SessionView::Review)
            )),
            _ => panic!("review control did not request the same Review page"),
        }
        assert!(!press(&mut workspace, &sender, KeyCode::Esc));
        assert!(
            workspace
                .history
                .last()
                .unwrap()
                .page
                .review_control
                .is_none()
        );
        assert_eq!(workspace.history.len(), 1);
    }

    #[test]
    fn turn_review_route_keeps_the_exact_turn_and_returns_to_it() {
        let row = session("harness.codex", "turn-session", "completed", None);
        let turn = RecordedTurn {
            harness_id: "harness.codex".into(),
            session_id: "turn-session".into(),
            turn_id: "turn-7".into(),
            worker_id: Some("worker-a".into()),
            snapshot_id: row.snapshot_id,
            observed_at_unix_ns: 0,
            lifecycle: Some(("completed".into(), None)),
        };
        let mut workspace = Workspace::new();
        workspace.history.push(HistoryView::new(
            HistorySelection::Turn(turn.clone()),
            session_history_page(&["Turn activity"]),
        ));
        let (sender, requests) = mpsc::channel();
        assert!(!workspace.key(
            &sender,
            event::KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL)
        ));
        let WorkspaceRequest::History {
            selection: HistorySelection::TurnReview(pinned),
            ..
        } = requests.try_recv().unwrap()
        else {
            panic!("expected a turn-scoped Review request")
        };
        assert_eq!(pinned.turn_id, "turn-7");
        assert_eq!(pinned.worker_id.as_deref(), Some("worker-a"));
        workspace.finish(Ok(WorkspaceResponse::History(review_page())));
        assert!(matches!(
            workspace.history.last().map(|view| &view.selection),
            Some(HistorySelection::TurnReview(turn)) if turn.turn_id == "turn-7"
        ));
        assert!(!press(&mut workspace, &sender, KeyCode::Esc));
        assert!(matches!(
            workspace.history.last().map(|view| &view.selection),
            Some(HistorySelection::Turn(turn)) if turn.turn_id == "turn-7"
        ));
    }

    #[test]
    fn exact_turn_review_opens_the_selected_edit_with_its_snapshot_proof() {
        let row = session("fixture.pi", "turn-session", "completed", None);
        let turn = RecordedTurn {
            harness_id: row.harness_id.clone(),
            session_id: row.session_id.clone(),
            turn_id: "turn-7".into(),
            worker_id: None,
            snapshot_id: row.snapshot_id,
            observed_at_unix_ns: 0,
            lifecycle: Some(("completed".into(), None)),
        };
        let mut page = review_page();
        page.snapshot.history_snapshot_id = turn.snapshot_id;
        page.history_identity = Some("verified".into());
        let pane = page.review_pane.clone().unwrap();
        page.evidence_tables.insert(
            pane,
            crate::evidence_view::EvidenceSpec {
                title: "Review",
                inspector: "Evidence",
                columns: &[("Event", 20)],
                empty: "No entries",
            }
            .table(
                ["Test passed", "1 file changed"]
                    .into_iter()
                    .map(|label| crate::evidence_view::EvidenceRow {
                        cells: vec![label.into()],
                        details: vec![],
                    })
                    .collect(),
            ),
        );
        page.features.turn_review_targets = Some(Box::new(TurnReviewTargets {
            selected: Some(1),
            events: vec![("test-event".into(), 0), ("exact-edit".into(), 9)],
        }));
        page.features.review_edit_preview = true;
        let actual = OperationDetailEntry {
            kind: OperationDetailKind::Edit,
            source_id: turn.harness_id.clone(),
            session_id: turn.session_id.clone(),
            worker_id: turn.worker_id.clone(),
            turn_id: turn.turn_id.clone(),
            operation_id: "edit-op".into(),
            event_id: "exact-edit".into(),
            revision: 9,
            label: "1 file changed".into(),
        };
        page.operation_details = vec![
            OperationDetailEntry {
                event_id: "other-edit".into(),
                ..actual.clone()
            },
            actual,
        ];
        let mut workspace = Workspace::new();
        workspace.history.push(HistoryView::new(
            HistorySelection::TurnReview(Box::new(turn.clone())),
            page,
        ));
        let (sender, requests) = mpsc::channel();
        assert_eq!(
            workspace
                .history
                .last()
                .unwrap()
                .page
                .ui
                .evidence_actual_row(),
            Some(1)
        );
        press(&mut workspace, &sender, KeyCode::Char('e'));
        assert!(
            matches!(requests.try_recv(), Ok(WorkspaceRequest::Work(WorkCommand::RevealReviewEdit(edit, _)))
            if edit.operation.event_id == "exact-edit" && edit.operation.revision == 9
                && edit.snapshot_id == turn.snapshot_id && edit.history_identity == "verified")
        );
    }

    #[test]
    fn prompt_history_opens_without_an_enable_action() {
        let row = session("harness.codex.exact", "prompt-session", "running", None);
        let anchor = WorkAnchor::from(&row);
        let mut workspace = Workspace::new();
        workspace.history.push(HistoryView::new(
            HistorySelection::Session(row, SessionView::Overview),
            session_history_page(&["Session overview"]),
        ));
        let (sender, requests) = mpsc::channel();
        press(&mut workspace, &sender, KeyCode::Char('P'));
        assert!(matches!(
            requests.try_recv(),
            Ok(WorkspaceRequest::Work(WorkCommand::Prompts(owner))) if owner == anchor
        ));
        let page = prompt_page(anchor.clone());
        workspace.finish(Ok(WorkspaceResponse::Work(WorkResult::PromptHistory(page))));
        assert_eq!(
            workspace.prompt_nav.as_ref().unwrap().selected_ordinal(),
            Some(1)
        );
        workspace.start_deferred_prompt_read(&sender);
        assert!(matches!(
            requests.try_recv(),
            Ok(WorkspaceRequest::Work(WorkCommand::RevealPrompt(entry, _)))
                if entry.event_id == "prompt-event"
        ));
        assert!(matches!(workspace.pending, Some(Change::PromptText(_))));
    }

    #[test]
    fn denied_prompt_page_shows_the_reason_without_inventing_capture_policy() {
        let row = session("harness.codex", "denied-session", "running", None);
        let anchor = WorkAnchor::from(&row);
        let mut workspace = Workspace::new();
        workspace.history.push(HistoryView::new(
            HistorySelection::Session(row, SessionView::Overview),
            session_history_page(&["Session overview"]),
        ));
        let (sender, requests) = mpsc::channel();
        press(&mut workspace, &sender, KeyCode::Char('P'));
        assert!(matches!(
            requests.try_recv(),
            Ok(WorkspaceRequest::Work(WorkCommand::Prompts(_)))
        ));
        let mut page = prompt_page(anchor);
        page.entries.clear();
        page.availability = crate::workbench::PromptAvailability::Denied(
            "The selected source could not be verified".into(),
        );
        workspace.finish(Ok(WorkspaceResponse::Work(WorkResult::PromptHistory(page))));
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let text = workspace_text(&mut workspace, width, height);
            assert!(
                text.contains("The selected source could not be verified"),
                "{text}"
            );
            assert!(!text.contains("Metadata only"), "{text}");
        }
    }

    #[test]
    fn inspector_prompts_open_the_navigator_and_escape_returns_to_the_section() {
        let row = session("harness.codex", "prompt-session", "running", None);
        let mut workspace = Workspace::new();
        workspace.history.push(HistoryView::new(
            HistorySelection::Session(row, SessionView::Overview),
            session_history_page(&["Session overview", "Session details"]),
        ));
        let (sender, requests) = mpsc::channel();
        assert!(!press(&mut workspace, &sender, KeyCode::Char('P')));
        assert!(matches!(
            requests.try_recv(),
            Ok(WorkspaceRequest::Work(WorkCommand::Prompts(anchor)))
                if anchor.session == "prompt-session"
        ));
        workspace.finish(Ok(WorkspaceResponse::Work(WorkResult::PromptHistory(
            crate::workbench::PromptHistoryPage {
                anchor: WorkAnchor {
                    source: "harness.codex".into(),
                    session: "prompt-session".into(),
                    worker: None,
                    turn: None,
                },
                retained: 1,
                retained_cap: 256,
                limited: false,
                older: None,
                availability: crate::workbench::PromptAvailability::Available,
                entries: vec![PromptEntry {
                    anchor: WorkAnchor {
                        source: "harness.codex".into(),
                        session: "prompt-session".into(),
                        worker: None,
                        turn: Some("turn-1".into()),
                    },
                    event_id: "event-1".into(),
                    revision: 0,
                    timestamp: 1,
                    snapshot_id: None,
                    history_identity: None,
                }],
            },
        ))));
        let navigator = workspace.prompt_nav.as_ref().unwrap();
        assert_eq!(navigator.status_line(), "");
        assert_eq!(workspace.focus(), keymap::Focus::PromptReader);
        workspace.start_deferred_prompt_read(&sender);
        assert!(matches!(
            requests.try_recv(),
            Ok(WorkspaceRequest::Work(WorkCommand::RevealPrompt(entry, _)))
                if entry.event_id == "event-1"
        ));
        assert!(matches!(workspace.pending, Some(Change::PromptText(_))));
        let rendered = workspace_text(&mut workspace, 120, 32);
        assert!(rendered.contains("Loading prompt"), "{rendered}");
        assert!(!rendered.contains("Source  harness.codex"), "{rendered}");
        assert!(!rendered.contains("turn-1"), "{rendered}");
        // A single Escape closes the direct reader, even while it is pending.
        assert!(!press(&mut workspace, &sender, KeyCode::Esc));
        assert!(workspace.prompt_nav.is_none());
        assert!(matches!(
            workspace.history.last().map(|view| &view.selection),
            Some(HistorySelection::Session(_, SessionView::Overview))
        ));
        assert!(!press(&mut workspace, &sender, KeyCode::Esc));
        assert!(
            workspace.history.is_empty(),
            "the next Esc returns to the roster"
        );
    }

    #[test]
    fn hash_in_filter_is_typed_and_shown_references_are_filterable_copyable_and_advertised() {
        let id = ExtensionId::parse("app.workspace-traces").unwrap();
        let trace_id = "0123456789abcdef0123456789abcdef";
        let mut page = empty_history_page();
        page.snapshot.panes.insert(
            id.clone(),
            agenturm_kernel::PaneModel {
                title: "Traces".into(),
                rows: vec![MetricRow {
                    label: "Trace".into(),
                    value: "Trace 1 · Codex".into(),
                }],
            },
        );
        page.initial_pane = Some(id.clone());
        let mut table = crate::EvidenceSpec {
            title: "Traces",
            inspector: "Execution tree",
            columns: &[("Root result", 3), ("Started", 5)],
            empty: "No trace evidence",
        }
        .table(vec![crate::EvidenceRow {
            cells: vec!["ok".into(), "00:00:00Z".into()],
            details: vec![MetricRow {
                label: "Owner".into(),
                value: "Codex session".into(),
            }],
        }]);
        table.references = vec![vec![MetricRow {
            label: "Trace".into(),
            value: trace_id.into(),
        }]];
        page.evidence_tables.insert(id, table);
        let mut workspace = Workspace::new();
        workspace.history.push(HistoryView::new(
            HistorySelection::All(WorkspaceView::Traces),
            page,
        ));
        let (sender, _) = mpsc::channel();

        // While `/` owns text, `#` is part of the filter draft, never the
        // References toggle.
        assert!(!press(&mut workspace, &sender, KeyCode::Char('/')));
        assert!(!press(&mut workspace, &sender, KeyCode::Char('#')));
        {
            let view = workspace.history.last().unwrap();
            assert!(!view.page.ui.selected_evidence().unwrap().show_references);
            assert!(view.page.ui.evidence_filter_label().unwrap().contains('#'));
        }
        assert!(!press(&mut workspace, &sender, KeyCode::Enter));
        {
            let view = workspace.history.last().unwrap();
            assert!(view.page.ui.evidence_visible().unwrap().is_empty());
            assert!(
                !workspace
                    .loaded_view()
                    .unwrap()
                    .plain_text()
                    .unwrap()
                    .contains(trace_id)
            );
        }
        assert!(!press(&mut workspace, &sender, KeyCode::Esc));

        // References remain hidden until explicitly shown, and copy/export
        // includes exact IDs only while `#` is on.
        assert!(!press(&mut workspace, &sender, KeyCode::Char('#')));
        {
            let view = workspace.history.last().unwrap();
            assert!(view.page.ui.selected_evidence().unwrap().show_references);
            assert!(view.page.ui.selected_evidence_has_references());
            assert!(
                view.page
                    .ui
                    .selected_evidence_references()
                    .iter()
                    .any(|row| row.label == "Trace" && row.value == trace_id)
            );
        }
        let shown = workspace.loaded_view().unwrap().plain_text().unwrap();
        assert!(shown.contains(&format!("Trace: {trace_id}")), "{shown}");
        workspace.message = None;
        let screen = workspace_text(&mut workspace, 120, 32);
        assert!(screen.contains("# refs"), "{screen}");
        let keymap_action =
            crate::keymap::find_action(crate::keymap::id::WORK_LOG_REFERENCES).unwrap();
        assert_eq!(keymap_action.label, "References");
        assert!(keymap_action.detail.contains("selected evidence row"));

        // A committed filter matches shown references, then drops the row
        // again when references are hidden.
        assert!(!press(&mut workspace, &sender, KeyCode::Char('/')));
        for ch in trace_id.chars() {
            assert!(!press(&mut workspace, &sender, KeyCode::Char(ch)));
        }
        assert!(!press(&mut workspace, &sender, KeyCode::Enter));
        assert_eq!(
            workspace.history.last().unwrap().page.ui.evidence_visible(),
            Some(&[0][..])
        );
        assert!(!press(&mut workspace, &sender, KeyCode::Char('#')));
        {
            let view = workspace.history.last().unwrap();
            assert!(view.page.ui.evidence_visible().unwrap().is_empty());
            assert!(
                !workspace
                    .loaded_view()
                    .unwrap()
                    .plain_text()
                    .unwrap()
                    .contains(trace_id)
            );
        }
        assert!(!press(&mut workspace, &sender, KeyCode::Esc));
        assert!(!press(&mut workspace, &sender, KeyCode::Char('#')));
        assert!(!press(&mut workspace, &sender, KeyCode::Enter));
        workspace.message = None;
        let expanded = workspace_text(&mut workspace, 120, 32);
        assert!(expanded.contains("Execution tree"), "{expanded}");
        assert!(expanded.contains("# refs"), "{expanded}");
    }

    #[test]
    fn evidence_filter_is_pane_local_and_survives_a_page_replacement() {
        let width = 80;
        let id = agenturm_kernel::ExtensionId::parse("app.session-activity").unwrap();
        let mut page = session_history_page(&[]);
        page.snapshot.panes.insert(
            id.clone(),
            agenturm_kernel::PaneModel {
                title: "Activity".into(),
                rows: Vec::new(),
            },
        );
        page.initial_pane = Some(id.clone());
        page.evidence_tables.insert(
            id.clone(),
            crate::EvidenceSpec {
                title: "Activity",
                inspector: "Event detail",
                columns: &[("Action", 2)],
                empty: "No activity",
            }
            .table(vec![
                crate::EvidenceRow {
                    cells: vec!["tool read".into()],
                    details: vec![MetricRow {
                        label: "Result".into(),
                        value: "passed".into(),
                    }],
                },
                crate::EvidenceRow {
                    cells: vec!["tool write".into()],
                    details: vec![MetricRow {
                        label: "Result".into(),
                        value: "failed".into(),
                    }],
                },
            ]),
        );
        let mut workspace = Workspace::new();
        workspace.history.push(HistoryView::new(
            HistorySelection::All(WorkspaceView::Activity),
            page,
        ));
        let (sender, _requests) = mpsc::channel();
        let view = workspace.history.last().unwrap();
        assert_eq!(view.page.ui.evidence_visible(), None);
        assert!(!press(&mut workspace, &sender, KeyCode::Char('/')));
        for ch in "write".chars() {
            press(&mut workspace, &sender, KeyCode::Char(ch));
        }
        assert!(!press(&mut workspace, &sender, KeyCode::Enter));
        let view = workspace.history.last().unwrap();
        assert_eq!(view.page.ui.evidence_visible(), Some(&[1][..]));
        assert!(
            view.page
                .ui
                .evidence_filter_label()
                .unwrap()
                .contains("write")
        );
        // A new page of the same pane keeps the committed filter.
        let mut next = session_history_page(&[]);
        next.snapshot.panes.insert(
            id.clone(),
            agenturm_kernel::PaneModel {
                title: "Activity".into(),
                rows: Vec::new(),
            },
        );
        next.initial_pane = Some(id.clone());
        next.evidence_tables.insert(
            id,
            crate::EvidenceSpec {
                title: "Activity",
                inspector: "Event detail",
                columns: &[("Action", 2)],
                empty: "No activity",
            }
            .table(vec![
                crate::EvidenceRow {
                    cells: vec!["tool write".into()],
                    details: vec![],
                },
                crate::EvidenceRow {
                    cells: vec!["tool read".into()],
                    details: vec![],
                },
            ]),
        );
        let mut replacement = PageView::new(next, false);
        replacement.inherit_filters(&workspace.history.last().unwrap().page);
        assert_eq!(replacement.ui.evidence_visible(), Some(&[0][..]));

        // At list focus Esc clears the committed query; an open row inspector
        // gets its own Esc first and must not edit a search behind the detail.
        press(&mut workspace, &sender, KeyCode::Enter);
        press(&mut workspace, &sender, KeyCode::Char('/'));
        press(&mut workspace, &sender, KeyCode::Esc);
        assert_eq!(
            workspace.history.last().unwrap().page.ui.evidence_visible(),
            Some(&[1][..])
        );
        press(&mut workspace, &sender, KeyCode::Esc);
        assert_eq!(
            workspace.history.last().unwrap().page.ui.evidence_visible(),
            None
        );
        let _ = width;
    }

    #[test]
    fn palette_exposes_review_workflow_tasks_search_and_incidents() {
        let mut workspace = Workspace::new();
        workspace.agents.catalog = Some(catalog(vec![session(
            "harness.codex",
            "palette",
            "running",
            None,
        )]));
        workspace.open_palette();
        let labels = workspace
            .palette
            .entries()
            .iter()
            .map(|entry| entry.label.as_str())
            .collect::<Vec<_>>();
        for expected in [
            "Review recorded work",
            "Workflow inbox",
            "Saved tasks",
            "Search saved tasks",
            "Workflow incidents",
            "To review",
        ] {
            assert!(labels.contains(&expected), "missing {expected}: {labels:?}");
        }
    }

    pub(super) fn prompt_page(anchor: WorkAnchor) -> crate::workbench::PromptHistoryPage {
        crate::workbench::PromptHistoryPage {
            entries: vec![PromptEntry {
                anchor: WorkAnchor {
                    turn: Some(anchor.turn.clone().unwrap_or("turn-1".into())),
                    ..anchor.clone()
                },
                event_id: "prompt-event".into(),
                revision: 0,
                timestamp: 1,
                snapshot_id: Some(9.into()),
                history_identity: Some("history".into()),
            }],
            anchor,
            retained: 1,
            retained_cap: 256,
            limited: false,
            older: None,
            availability: crate::workbench::PromptAvailability::Available,
        }
    }

    pub(super) fn workspace_text(workspace: &mut Workspace, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| draw_workspace(frame, workspace))
            .unwrap();
        terminal.backend().to_string()
    }

    fn inline_private_fixture() -> (Workspace, mpsc::Receiver<()>, Arc<AtomicBool>) {
        let anchor = WorkAnchor {
            source: "harness.fixture".into(),
            session: "private-session".into(),
            worker: None,
            turn: None,
        };
        let mut page = prompt_page(anchor.clone());
        page.entries[0].timestamp = 1_700_000_060_000_000_000;
        let mut older = page.entries[0].clone();
        older.event_id = "older-prompt".into();
        older.timestamp = 1_700_000_000_000_000_000;
        page.entries.push(older);
        let mut nav = prompt::PromptNavigator::new(prompt::PromptScope::session(
            &anchor,
            prompt::PromptCapture::Enabled,
        ));
        let token = nav.begin_load();
        nav.accept_page(
            token,
            page.entries
                .iter()
                .map(prompt::PromptRequest::from)
                .collect(),
            prompt::PromptPageMeta::default(),
        );
        let prompt::PromptInput::Read { epoch, entry, .. } = nav.key(KeyCode::Right) else {
            panic!("read requested");
        };
        let (_frames, received) = mpsc::channel();
        let (acknowledgement, ack) = mpsc::channel();
        let guarded = Arc::new(AtomicBool::new(true));
        let receiver = PromptReceiver {
            frames: received,
            acknowledgement,
            active: Arc::new(Mutex::new(true)),
            guarded_active: Arc::clone(&guarded),
            kind: PromptKind::User,
        };
        assert_eq!(
            nav.accept_reader_presentation(
                epoch,
                (entry.event_id, entry.revision),
                prompt::PromptPresentation::normalized(
                    "PRIVATE_FIRST_LINE_MARKER".into(),
                    Some("PRIVATE_FIRST_LINE_MARKER".into()),
                    0,
                    false
                ),
                receiver,
                Instant::now()
            ),
            prompt::PromptAccepted::Accepted
        );
        let mut workspace = Workspace::new();
        workspace.prompt_nav = Some(nav);
        (workspace, ack, guarded)
    }

    #[test]
    fn inline_local_reader_clears_on_navigation_and_never_caches_a_prompt_label() {
        for action in 0..5 {
            let (mut workspace, ack, guarded) = inline_private_fixture();
            let (sender, _requests) = mpsc::channel();
            for (width, height) in [(120, 32), (80, 24), (60, 18)] {
                assert!(
                    workspace_text(&mut workspace, width, height)
                        .contains("PRIVATE_FIRST_LINE_MARKER")
                );
            }
            workspace.key(
                &sender,
                event::KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL),
            );
            press(&mut workspace, &sender, KeyCode::F(1));
            assert!(!workspace.palette.is_open() && !workspace.help.is_open());
            match action {
                0 => {
                    press(&mut workspace, &sender, KeyCode::Esc);
                }
                1 => {
                    press(&mut workspace, &sender, KeyCode::Char('['));
                }
                2 => {
                    assert!(
                        !workspace
                            .prompt_nav
                            .as_ref()
                            .unwrap()
                            .reader_ref()
                            .unwrap()
                            .expired(Instant::now() + Duration::from_secs(26))
                    );
                    press(&mut workspace, &sender, KeyCode::Esc);
                }
                3 => {
                    guarded.store(false, Ordering::Release);
                    assert!(
                        !workspace
                            .prompt_nav
                            .as_ref()
                            .unwrap()
                            .reader_ref()
                            .unwrap()
                            .expired(Instant::now())
                    );
                    press(&mut workspace, &sender, KeyCode::Esc);
                }
                _ => {
                    assert!(workspace.key(
                        &sender,
                        event::KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)
                    ));
                    assert!(workspace.redact_prompt_nav(true));
                }
            }
            assert!(ack.try_recv().is_err(), "local prompts do not use an ACK");
            for (width, height) in [(120, 32), (80, 24), (60, 18)] {
                assert!(
                    !workspace_text(&mut workspace, width, height)
                        .contains("PRIVATE_FIRST_LINE_MARKER")
                );
            }
            workspace.acknowledge_redaction();
            assert!(ack.try_recv().is_err());
        }
    }

    #[test]
    fn prompt_reader_keeps_keyboard_and_pointer_section_navigation_available() {
        for (width, height) in [(60, 24), (80, 24), (120, 32)] {
            for action in 0..5 {
                let (mut workspace, _, _) = inline_private_fixture();
                workspace.history.push(HistoryView::new(
                    HistorySelection::Session(
                        session("harness.fixture", "private-session", "running", None),
                        SessionView::Overview,
                    ),
                    session_history_page(&["Session overview", "Session details"]),
                ));
                let (sender, requests) = mpsc::channel();
                let screen = workspace_text(&mut workspace, width, height);
                assert!(screen.contains("PRIVATE_FIRST_LINE_MARKER"));
                match action {
                    0 => {
                        press(&mut workspace, &sender, KeyCode::Tab);
                    }
                    1 => {
                        press(&mut workspace, &sender, KeyCode::BackTab);
                    }
                    2 => {
                        workspace.key(
                            &sender,
                            event::KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL),
                        );
                    }
                    3 => {
                        press(&mut workspace, &sender, KeyCode::Char('1'));
                    }
                    4 => {
                        assert!(mouse_at(
                            &mut workspace,
                            &sender,
                            &screen,
                            "Changes",
                            event::MouseEventKind::Down(event::MouseButton::Left)
                        ));
                    }
                    _ => unreachable!(),
                }
                assert!(
                    workspace.prompt_nav.is_none(),
                    "action {action}, width {width}"
                );
                assert!(
                    !workspace_text(&mut workspace, width, height)
                        .contains("PRIVATE_FIRST_LINE_MARKER")
                );
                if matches!(action, 3) {
                    assert!(workspace.history.is_empty());
                } else {
                    assert!(
                        matches!(requests.try_recv(), Ok(WorkspaceRequest::History { .. }))
                            || workspace.inspector_tab() == inspector::Tab::Overview
                    );
                }
            }
        }
    }

    #[test]
    fn compact_prompt_chooser_accepts_clicks_without_clicking_through_modals() {
        let (mut workspace, _, _) = inline_private_fixture();
        let (sender, requests) = mpsc::channel();
        let click = event::MouseEventKind::Down(event::MouseButton::Left);
        let screen = workspace_text(&mut workspace, 80, 24);
        assert!(mouse_at(
            &mut workspace,
            &sender,
            &screen,
            "Request · 2023-11-14 22:14:20Z",
            click
        ));
        assert!(workspace.prompt_nav.as_ref().unwrap().chooser_open());
        let screen = workspace_text(&mut workspace, 80, 24);
        assert!(mouse_at(
            &mut workspace,
            &sender,
            &screen,
            "2023-11-14 22:13:20Z",
            click
        ));
        assert!(!workspace.prompt_nav.as_ref().unwrap().chooser_open());
        assert!(matches!(requests.try_recv(),
            Ok(WorkspaceRequest::Work(WorkCommand::RevealPrompt(entry, _))) if entry.event_id == "older-prompt"));

        let (mut workspace, _, _) = inline_private_fixture();
        let screen = workspace_text(&mut workspace, 120, 32);
        workspace.open_help();
        assert!(!mouse_at(
            &mut workspace,
            &sender,
            &screen,
            "2023-11-14 22:14:20Z",
            click
        ));
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn prompt_pointer_selects_the_rendered_request_and_scrolls_the_reader() {
        let (mut workspace, _, _) = inline_private_fixture();
        let (sender, requests) = mpsc::channel();
        let screen = workspace_text(&mut workspace, 120, 32);
        assert!(mouse_at(
            &mut workspace,
            &sender,
            &screen,
            "PRIVATE_FIRST_LINE_MARKER",
            event::MouseEventKind::ScrollDown
        ));
        assert!(mouse_at(
            &mut workspace,
            &sender,
            &screen,
            "2023-11-14 22:14:20Z",
            event::MouseEventKind::Down(event::MouseButton::Left)
        ));
        assert!(matches!(requests.try_recv(),
            Ok(WorkspaceRequest::Work(WorkCommand::RevealPrompt(entry, _))) if entry.event_id == "prompt-event"));
        assert!(!workspace_text(&mut workspace, 120, 32).contains("PRIVATE_FIRST_LINE_MARKER"));
    }

    #[test]
    fn local_inline_prompt_does_not_use_a_revocable_display_gate() {
        let (mut workspace, ack, guarded) = inline_private_fixture();
        guarded.store(false, Ordering::Release);
        assert!(workspace.private_display_gate().is_none());
        assert!(workspace_text(&mut workspace, 80, 24).contains("PRIVATE_FIRST_LINE_MARKER"));
        assert!(ack.try_recv().is_err());
        let (sender, _) = mpsc::channel();
        press(&mut workspace, &sender, KeyCode::Esc);
        assert!(!workspace_text(&mut workspace, 80, 24).contains("PRIVATE_FIRST_LINE_MARKER"));
    }

    #[test]
    fn an_unavailable_main_session_key_does_not_mutate_a_local_prompt_reader() {
        let (mut workspace, ack, _guarded) = inline_private_fixture();
        let (sender, requests) = mpsc::channel();
        press(&mut workspace, &sender, KeyCode::Char('m'));
        assert!(workspace_text(&mut workspace, 80, 24).contains("PRIVATE_FIRST_LINE_MARKER"));
        assert!(workspace.redact_then_acknowledge.is_none());
        assert!(ack.try_recv().is_err());
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn cancelled_review_export_cannot_copy_or_consume_a_replacement_form() {
        let mut workspace = Workspace::new();
        workspace.history.push(HistoryView::new(
            HistorySelection::Session(
                session("harness.fixture", "review", "completed", None),
                SessionView::Review,
            ),
            review_page(),
        ));
        let (sender, requests) = mpsc::channel();
        press(&mut workspace, &sender, KeyCode::Char('x'));
        for ch in "/original".chars() {
            press(&mut workspace, &sender, KeyCode::Char(ch));
        }
        press(&mut workspace, &sender, KeyCode::Enter);
        assert!(matches!(
            requests.try_recv(),
            Ok(WorkspaceRequest::Work(WorkCommand::ReviewReceipt(_)))
        ));
        press(&mut workspace, &sender, KeyCode::Esc);
        press(&mut workspace, &sender, KeyCode::Char('x'));
        workspace.finish(Ok(WorkspaceResponse::Work(WorkResult::ReviewDocument {
            title: "Review".into(),
            text: "OLD_EXPORT_MUST_NOT_COPY".into(),
            scope: "original".into(),
        })));
        assert!(workspace.view_io.clipboard.is_none());
        assert_eq!(
            workspace.view_io.review_form.as_ref().unwrap().directory,
            ""
        );
        assert!(workspace.message.as_ref().unwrap().contains("Discarded"));
    }

    #[test]
    fn roster_and_exact_turn_prompt_routes_render_and_restore_their_origin() {
        for from_turn in [false, true] {
            let mut workspace = Workspace::new();
            let row = session("harness.fixture", "scoped", "running", None);
            workspace.agents.update(catalog(vec![row.clone()]));
            if from_turn {
                let turn = RecordedTurn {
                    harness_id: row.harness_id.clone(),
                    session_id: row.session_id.clone(),
                    worker_id: None,
                    turn_id: "exact-turn".into(),
                    snapshot_id: row.snapshot_id,
                    observed_at_unix_ns: 0,
                    lifecycle: None,
                };
                workspace.history.push(HistoryView::new(
                    HistorySelection::Turn(turn),
                    session_history_page(&["Turn"]),
                ));
            }
            let (sender, requests) = mpsc::channel();
            press(&mut workspace, &sender, KeyCode::Char('P'));
            let WorkspaceRequest::Work(WorkCommand::Prompts(anchor)) = requests.try_recv().unwrap()
            else {
                panic!("prompt route");
            };
            assert_eq!(anchor.turn.as_deref(), from_turn.then_some("exact-turn"));
            workspace.finish(Ok(WorkspaceResponse::Work(WorkResult::PromptHistory(
                prompt_page(anchor),
            ))));
            for (width, height) in [(120, 32), (80, 24), (60, 18)] {
                assert!(workspace_text(&mut workspace, width, height).contains("Request"));
            }
            press(&mut workspace, &sender, KeyCode::Esc);
            assert!(workspace.prompt_nav.is_none());
            assert_eq!(workspace.history.len(), usize::from(from_turn));
            assert_eq!(workspace.agents.current(), Some(&row));
        }
    }

    #[test]
    fn agents_navigation_supersedes_a_pending_destination_instead_of_ignoring_the_key() {
        let mut workspace = Workspace::new();
        let (sender, requests) = mpsc::channel();
        workspace.navigate(&sender, Destination::Activity);
        assert!(matches!(
            requests.try_recv(),
            Ok(WorkspaceRequest::History { .. })
        ));
        assert!(workspace.pending.is_some());
        press(&mut workspace, &sender, KeyCode::Char('1'));
        workspace.finish(Ok(WorkspaceResponse::History(session_history_page(&[
            "Activity",
        ]))));
        assert!(workspace.history.is_empty());
        assert!(workspace.pending.is_none());
        assert!(workspace.message.as_deref().unwrap().contains("Discarded"));
    }

    #[test]
    fn palette_actions_use_their_real_context_instead_of_conflicting_letters() {
        let mut workspace = Workspace::new();
        let (sender, requests) = mpsc::channel();
        workspace.work = Some(Workbench::new(
            WorkResult::Tasks {
                items: vec![],
                older: None,
            },
            None,
        ));
        workspace.run_action(&sender, keymap::id::TASK_DECISION_ADD);
        assert!(requests.try_recv().is_err());
        assert!(!workspace.work.as_ref().unwrap().editing());
        assert!(workspace.message.as_ref().unwrap().contains("Decisions"));
        workspace.work = None;
        let anchor = WorkAnchor {
            source: "harness.fixture".into(),
            session: "prompt".into(),
            worker: None,
            turn: None,
        };
        workspace.request(
            &sender,
            WorkspaceRequest::Work(WorkCommand::Prompts(anchor.clone())),
            Change::Work(Some(anchor.clone())),
        );
        requests.try_recv().unwrap();
        let mut page = prompt_page(anchor.clone());
        page.older = Some(crate::workbench::PromptHistoryCursor {
            timestamp: 1,
            event_id: "prompt-event".into(),
            snapshot_id: 9.into(),
            history_identity: "history".into(),
        });
        workspace.finish(Ok(WorkspaceResponse::Work(WorkResult::PromptHistory(page))));
        // Prompt pages load without auto-reading; request-list paging works
        // from the navigator focus.
        workspace.run_action(&sender, keymap::id::PROMPT_EARLIER_PAGE);
        assert!(
            matches!(requests.try_recv(), Ok(WorkspaceRequest::Work(WorkCommand::PromptPage { anchor: selected, before: Some(_) })) if selected == anchor)
        );
    }

    #[test]
    fn empty_decisions_do_not_advertise_superseding_in_help_or_palette() {
        let mut workspace = Workspace::new();
        let mut work = Workbench::new(
            WorkResult::Tasks {
                items: vec![],
                older: None,
            },
            None,
        );
        work.apply(WorkResult::TaskDecisions {
            id: 1,
            revision: Some(4),
            items: vec![],
        });
        workspace.work = Some(work);
        assert!(workspace.empty_decisions());
        let entries = workspace.palette_entries();
        assert!(
            entries
                .iter()
                .any(|entry| entry.key == keymap::id::TASK_DECISION_ADD)
        );
        assert!(
            !entries
                .iter()
                .any(|entry| entry.key == keymap::id::TASK_DECISION_SUPERSEDE)
        );
        workspace.open_help();
        let help = workspace_text(&mut workspace, 80, 24);
        assert!(help.contains("KEY ACTIONS"), "{help}");
        assert!(help.contains("Add decision"), "{help}");
        assert!(help.contains("Back"), "{help}");
        assert!(
            !workspace
                .help
                .lines()
                .iter()
                .any(|line| line.text.contains("Supersede"))
        );
        workspace.help.close();
        let (sender, _) = mpsc::channel();
        press(&mut workspace, &sender, KeyCode::Char('n'));
        assert!(workspace.work.as_ref().is_some_and(Workbench::editing));
        assert!(workspace.empty_decisions());
        assert!(
            !workspace
                .palette_entries()
                .iter()
                .any(|entry| entry.key == keymap::id::TASK_DECISION_SUPERSEDE)
        );
        assert_eq!(
            workspace.action_unavailable(keymap::id::TASK_DECISION_SUPERSEDE),
            Some("No decision version is selected")
        );
        workspace.open_help();
        let help = workspace_text(&mut workspace, 80, 24);
        assert!(
            !workspace
                .help
                .lines()
                .iter()
                .any(|line| line.text.contains("Supersede")),
            "{help}"
        );
    }

    #[test]
    fn collection_diagnostics_actions_follow_the_opening_context() {
        let (sender, _) = mpsc::channel();
        let mut workspace = Workspace::new();
        let row = session("harness.pi.fixture", "selected", "completed", None);
        workspace.agents.update(catalog(vec![row.clone()]));
        press(&mut workspace, &sender, KeyCode::Char('d'));
        let command = workspace_text(&mut workspace, 80, 24);
        assert!(command.contains("KEY ACTIONS"), "{command}");
        assert!(command.contains("N Recorded failures"), "{command}");
        assert!(command.contains("P Prompt history"), "{command}");
        assert!(!command.contains("Selected session traces"), "{command}");
        assert!(!command.contains("All-source Metrics"), "{command}");
        press(&mut workspace, &sender, KeyCode::Esc);

        workspace.history.push(HistoryView::new(
            HistorySelection::Session(row.clone(), SessionView::Overview),
            session_history_page(&["Session overview"]),
        ));
        press(&mut workspace, &sender, KeyCode::Char('d'));
        let history_help = workspace_text(&mut workspace, 80, 24);
        assert!(history_help.contains("KEY ACTIONS"), "{history_help}");
        assert!(
            history_help.contains("Selected session traces"),
            "{history_help}"
        );
        assert!(
            history_help.contains("All-source Metrics"),
            "{history_help}"
        );
        assert!(history_help.contains("Esc Back"), "{history_help}");
        assert!(
            !history_help.contains("N Recorded failures"),
            "{history_help}"
        );
        press(&mut workspace, &sender, KeyCode::Esc);

        workspace.history.clear();
        workspace.work = Some(Workbench::new(
            WorkResult::Tasks {
                items: vec![],
                older: None,
            },
            None,
        ));
        workspace.run_action(&sender, keymap::id::DIAGNOSTICS);
        let workbench_help = workspace_text(&mut workspace, 80, 24);
        assert!(workbench_help.contains("KEY ACTIONS"), "{workbench_help}");
        assert!(
            workbench_help.contains("Search saved tasks"),
            "{workbench_help}"
        );
        assert!(
            workbench_help.contains("Task decisions"),
            "{workbench_help}"
        );
        assert!(workbench_help.contains("Esc Back"), "{workbench_help}");
        assert!(
            !workbench_help.contains("N Recorded failures"),
            "{workbench_help}"
        );
    }

    #[test]
    fn contextual_help_screen_keeps_words_intact_at_80x24() {
        let (sender, _) = mpsc::channel();
        let mut workspace = Workspace::new();
        let row = session("harness.pi.fixture", "selected", "completed", None);
        workspace.agents.update(catalog(vec![row.clone()]));
        press(&mut workspace, &sender, KeyCode::Char('?'));
        let screen = workspace_text(&mut workspace, 80, 24);
        let flat: String = screen
            .chars()
            .map(|ch| {
                if ch.is_alphanumeric() || ch.is_whitespace() || "→—·:?/.,()-".contains(ch) {
                    ch
                } else {
                    ' '
                }
            })
            .collect();
        let flat = flat.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            flat.contains("Older open requests remain in History → Attention and Home"),
            "{screen}"
        );
        assert!(flat.contains("N Recorded failures"), "{screen}");
        assert!(flat.contains("P Prompt history"), "{screen}");
        press(&mut workspace, &sender, KeyCode::Esc);

        workspace.history.push(HistoryView::new(
            HistorySelection::Session(row, SessionView::Overview),
            session_history_page(&["Session overview"]),
        ));
        press(&mut workspace, &sender, KeyCode::Char('?'));
        let screen = workspace_text(&mut workspace, 80, 24);
        let flat: String = screen
            .chars()
            .map(|ch| {
                if ch.is_alphanumeric() || ch.is_whitespace() || "→—·:?/.,()-".contains(ch) {
                    ch
                } else {
                    ' '
                }
            })
            .collect();
        let flat = flat.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(flat.contains("Selected session traces"), "{screen}");
        assert!(flat.contains("All-source Metrics"), "{screen}");
        assert!(flat.contains("Esc Back one layer"), "{screen}");
        assert!(
            flat.contains("Recorded lifecycle describes stored evidence, not live process state."),
            "{screen}"
        );
    }

    #[test]
    fn prompt_result_polling_stays_bounded_while_prompt_ui_is_active() {
        let result_poll = Duration::from_millis(32);
        let idle_poll = Duration::from_millis(80);
        assert_eq!(
            next_poll_wait(true, true, result_poll, idle_poll),
            PROMPT_RESULT_POLL
        );
        assert_eq!(PROMPT_RESULT_POLL, Duration::from_millis(1));
        assert_eq!(
            next_poll_wait(false, true, result_poll, idle_poll),
            result_poll
        );
        assert_eq!(
            next_poll_wait(false, false, result_poll, idle_poll),
            idle_poll
        );
    }

    #[test]
    fn prompt_body_render_gap_separates_shell_and_cached_reveal_frames() {
        let drawn = Instant::now();
        assert_eq!(
            prompt_body_wait(Some(drawn), drawn, true),
            Some(PROMPT_BODY_RENDER_GAP)
        );
        assert_eq!(
            prompt_body_wait(Some(drawn), drawn + PROMPT_BODY_RENDER_GAP, true),
            None
        );
        assert_eq!(prompt_body_wait(Some(drawn), drawn, false), None);
        assert_eq!(prompt_body_wait(None, drawn, true), None);
    }
    #[test]
    fn collection_diagnostics_separates_source_errors_from_recorded_agent_failures() {
        let (sender, requests) = mpsc::channel();
        let mut workspace = Workspace::new();
        let mut failed = session("harness.pi", "failed-run", "failed", None);
        failed.task_title = Some("Provider failure fixture".into());
        let ready = session("harness.pi", "ready-run", "completed", None);
        let mut page = catalog(vec![failed, ready]);
        page.notice = Some(
            "1 source unavailable · showing saved history · open diagnostics for collection status\nharness.pi.broken: AdmissionPoll: source header invalid /home/private/config.json token=SECRET123"
                .into(),
        );
        workspace.agents.update(page);
        workspace.backfill = Some(BackfillProgress {
            state: BackfillState::Completed,
            phase: Some(BackfillPhase::Messages),
            selected_sessions: 2,
        });
        let before = workspace_text(&mut workspace, 80, 24);
        assert!(before.contains("1 source unavailable"), "{before}");
        assert!(before.contains("Provider failure fixture"), "{before}");
        workspace.message = Some("Auto-refresh paused · p resume".into());
        let paused = workspace_text(&mut workspace, 80, 24);
        assert!(paused.contains("Auto-refresh paused"), "{paused}");
        assert!(!press(&mut workspace, &sender, KeyCode::Char('d')));
        assert_eq!(workspace.help.title(), "Collection diagnostics");
        let diagnostics = workspace_text(&mut workspace, 80, 24);
        assert!(diagnostics.contains("KEY ACTIONS"), "{diagnostics}");
        assert!(diagnostics.contains("N Recorded failures"), "{diagnostics}");
        for marker in [
            "Collection diagnostics",
            "COLLECTION STATUS",
            "Disconnected",
            "Next: check the source connection, then retry",
            "Current notice · Auto-refresh paused · p resume",
            "RECORDED AGENT FAILURES",
            "Provider failure fixture · Pi · failed",
            "Recorded findings are separate from collection health",
            "latest 10 sessions per runtime",
            "48 hours",
            "Opening saved history does not start collection",
            "Freshness",
            "Coverage",
        ] {
            assert!(diagnostics.contains(marker), "{marker}\n{diagnostics}");
        }
        assert!(!diagnostics.contains("SECRET123"), "{diagnostics}");
        assert!(!diagnostics.contains("/home/private"), "{diagnostics}");
        assert!(
            diagnostics.find("COLLECTION STATUS").unwrap()
                < diagnostics.find("Auto-refresh paused").unwrap(),
            "transient notice displaced collection status:\n{diagnostics}"
        );
        let full_help = workspace
            .help
            .lines()
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        for marker in [
            "DETAILS",
            "harness.pi.broken · AdmissionPoll: source header invalid <path> <redacted>",
        ] {
            assert!(full_help.contains(marker), "{marker}\n{full_help}");
        }
        assert!(!full_help.contains("SECRET123"), "{full_help}");
        assert!(!full_help.contains("/home/private"), "{full_help}");
        assert!(!diagnostics.contains("ready-run"), "{diagnostics}");
        assert!(!press(&mut workspace, &sender, KeyCode::Esc));
        assert_eq!(workspace_text(&mut workspace, 80, 24), paused);
        // The separate Recorded findings command still opens workspace Findings.
        assert!(!press(&mut workspace, &sender, KeyCode::Char('7')));
        assert!(matches!(
            requests.try_recv().unwrap(),
            WorkspaceRequest::History {
                selection: HistorySelection::All(WorkspaceView::Findings),
                ..
            }
        ));
    }

    #[test]
    fn palette_names_collection_diagnostics_and_recorded_findings_separately() {
        let actions: Vec<_> = keymap::ACTIONS
            .iter()
            .filter(|action| {
                action.id == keymap::id::DIAGNOSTICS || action.id == keymap::id::GO_FINDINGS
            })
            .collect();
        assert_eq!(actions.len(), 2);
        let diagnostics = actions
            .iter()
            .find(|action| action.id == keymap::id::DIAGNOSTICS)
            .unwrap();
        assert_eq!(diagnostics.label, "Collection diagnostics");
        assert!(diagnostics.detail.contains("Source read errors"));
        assert!(!diagnostics.detail.contains("Recorded findings"));
        let findings = actions
            .iter()
            .find(|action| action.id == keymap::id::GO_FINDINGS)
            .unwrap();
        assert_eq!(findings.label, "Recorded findings");
        assert!(findings.detail.contains("not collection health"));
    }

    #[test]
    fn finding_source_permission_denial_updates_the_inspected_occurrence() {
        let pane = ExtensionId::parse("app.workspace-findings").unwrap();
        let source = ExtensionId::parse("harness.codex.fixture").unwrap();
        let pinned = 72.into();
        let mut page = empty_history_page();
        page.history_identity = Some("finding-history".into());
        page.snapshot.history_snapshot_id = pinned;
        page.initial_pane = Some(pane.clone());
        page.snapshot.panes.insert(
            pane.clone(),
            agenturm_kernel::PaneModel {
                title: "Findings".into(),
                rows: Vec::new(),
            },
        );
        page.features.findings = Some((
            pane,
            crate::FindingsPage {
                groups: vec![crate::FindingGroup {
                    source_id: source.clone(),
                    kind: "Tool",
                    severity: "error".into(),
                    signal: "shell · failed".into(),
                    occurrences: vec![crate::FindingOccurrence {
                        position: ObservationPosition {
                            observed_at_unix_ns: 12,
                            harness_id: source.as_str().into(),
                            event_id: "selected-command".into(),
                            revision: 1,
                            snapshot_id: pinned,
                        },
                        identity: agenturm_kernel::ObservationIdentity::session("fixture-session"),
                        evaluation: None,
                        source: Some(crate::FindingSource::Command("opaque".into())),
                        details: Vec::new(),
                        related_signals: Vec::new(),
                        availability: crate::FindingAvailability::Available,
                    }],
                }],
                snapshot_id: pinned,
                scanned: 1,
                has_older: false,
                evaluation_partial: false,
                retained_mode: agenturm_kernel::retained_history::RetainedFindingMode::Projected,
            },
        ));
        let mut workspace = Workspace::new();
        workspace.history.push(HistoryView::new(
            HistorySelection::All(WorkspaceView::Findings),
            page,
        ));
        let (sender, _) = mpsc::channel();
        assert!(!press(&mut workspace, &sender, KeyCode::Enter));
        assert!(!press(&mut workspace, &sender, KeyCode::Enter));
        workspace.pending = Some(Change::FindingSource { cancelled: false });
        workspace.finish(Err(crate::FINDING_PERMISSION_REQUIRED.into()));
        assert_eq!(
            workspace.message.as_deref(),
            Some(crate::FINDING_PERMISSION_REQUIRED)
        );
        let screen = workspace_text(&mut workspace, 120, 24);
        assert!(screen.contains("Evidence  Permission required"), "{screen}");
        assert!(!screen.contains("s · command source"), "{screen}");
    }
}

#[cfg(test)]
mod inbox_route_tests {
    use super::*;
    use crate::evidence_inbox::{InboxAvailability, InboxCatalog, InboxRouteLookup, InboxState};
    use agenturm_kernel::exception_candidates::reduce_exception_candidates;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn empty_inbox_state() -> InboxState {
        let reduction = reduce_exception_candidates(&[], &[], false);
        InboxState::from_reduction(
            &reduction,
            &InboxCatalog::default(),
            &InboxRouteLookup::default(),
            InboxAvailability::Ready,
        )
    }

    fn screen(workspace: &mut Workspace, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| draw_workspace(frame, workspace))
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    #[test]
    fn opt_in_inbox_renders_in_home_route_and_esc_returns_to_agents() {
        let mut workspace = Workspace::new();
        workspace.home.active = true;
        workspace.inbox_state = Some(empty_inbox_state());
        let rendered = screen(&mut workspace, 80, 24);
        assert!(rendered.contains("Agenturm · Review"), "{rendered}");
        assert!(rendered.contains("No runs need review"), "{rendered}");
        let (sender, requests) = mpsc::channel();
        assert!(!workspace.key(&sender, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(!workspace.home.active);
        assert!(workspace.inbox_state.is_none());
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn opt_in_inbox_keys_filter_and_request_reload_without_leaving_shell() {
        let mut workspace = Workspace::new();
        workspace.home.active = true;
        workspace.inbox_state = Some(empty_inbox_state());
        let (sender, requests) = mpsc::channel();
        assert!(!workspace.key(
            &sender,
            KeyEvent::new(KeyCode::Char('f'), KeyModifiers::SHIFT)
        ));
        assert_eq!(
            workspace.inbox_state.as_ref().unwrap().filter(),
            crate::evidence_inbox::InboxFilter::NeedsResponse
        );
        assert!(!workspace.key(
            &sender,
            KeyEvent::new(KeyCode::Char('r'), KeyModifiers::SHIFT)
        ));
        assert!(matches!(
            requests.try_recv(),
            Ok(WorkspaceRequest::EvidenceInbox)
        ));
        assert!(workspace.pending.is_some());
        let rendered = screen(&mut workspace, 60, 18);
        assert!(rendered.contains("Agenturm · Review"), "{rendered}");
        assert!(rendered.contains("Needs you"), "{rendered}");
    }
}

#[cfg(test)]
mod chooser_tests {
    use super::*;
    use crate::workspace::command_center::CatalogLabels;

    #[test]
    fn session_chooser_distinguishes_duplicate_titles_and_keeps_unicode() {
        let mut first = tests::session("harness.pi", "same-session-id", "working", None);
        first.task_title = Some("Checkout review · 支払い".into());
        first.project_path = Some("/work/payments-web".into());
        first.project_origin = Some(ProjectOrigin::NativeRecordedWorkspace);
        first.updated_at_unix_ns = 1_800_000_000_000_000_000;
        let mut second = first.clone();
        second.harness_id = "harness.claude".into();
        second.worker_id = Some("worker-opaque-id".into());
        second.state = Some("completed".into());
        second.updated_at_unix_ns = 1_800_000_060_000_000_000;
        let mut labels = CatalogLabels::default();
        labels.update(&[first.clone(), second.clone()]);
        let a = session_choice_label(&labels, &first, true, None);
        let b = session_choice_label(&labels, &second, true, None);
        assert_ne!(a, b);
        assert!(a.contains("支払い"), "{a}");
        assert!(a.contains("payments-web"), "{a}");
        for text in [&a, &b] {
            assert!(!text.contains("same-session-id"), "{text}");
            assert!(!text.contains("worker-opaque-id"), "{text}");
            assert!(!text.contains("harness."), "{text}");
        }
        assert!(b.contains("worker"), "{b}");
        assert!(b.contains("Claude Code"), "{b}");
        let detail = session_choice_detail(&labels, &second);
        assert!(detail.contains("completed"), "{detail}");
        assert!(!detail.contains("worker-opaque-id"), "{detail}");
    }

    #[test]
    fn session_chooser_breaks_identical_metadata_ties_without_raw_ids() {
        let mut first = tests::session("harness.pi", "session-one", "completed", None);
        first.task_title = Some("Same title".into());
        first.updated_at_unix_ns = 1_800_000_000_000_000_000;
        let mut second = first.clone();
        second.session_id = "session-two".into();
        let mut labels = CatalogLabels::default();
        labels.update(&[first.clone(), second.clone()]);
        let base = session_choice_label(&labels, &first, true, None);
        let tied = session_choice_label(&labels, &second, true, Some(2));
        assert_ne!(base, tied);
        assert!(tied.contains("run 2"), "{tied}");
        assert!(!tied.contains("session-one") && !tied.contains("session-two"));
    }
}

#[cfg(test)]
mod collision_fixture_tests {
    use super::*;
    use crate::workspace::command_center::CatalogLabels;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn collision_fixture() -> (Vec<RecordedSession>, CatalogLabels) {
        let mut main = tests::session("harness.pi", "shared-session", "working", None);
        main.worker_id = Some("worker-a".into());
        main.task_title = Some("Checkout review".into());
        main.turn_id = Some("shared-turn".into());
        main.project_path = Some("/work/payments-web".into());
        main.project_origin = Some(ProjectOrigin::NativeRecordedWorkspace);
        main.snapshot_id = 11.into();
        main.history_identity = Some("history-pi".into());
        main.updated_at_unix_ns = 1_800_000_000_000_000_000;
        let mut second = main.clone();
        second.harness_id = "harness.claude".into();
        second.worker_id = Some("worker-a".into());
        second.history_identity = Some("history-claude".into());
        second.updated_at_unix_ns = 1_800_000_060_000_000_000;
        let mut sibling = main.clone();
        sibling.worker_id = Some("worker-b".into());
        sibling.snapshot_id = 12.into();
        let mut labels = CatalogLabels::default();
        labels.update(&[main.clone(), second.clone(), sibling.clone()]);
        (vec![main, second, sibling], labels)
    }

    #[test]
    fn collision_fixture_keeps_source_worker_turn_and_review_identity_separate() {
        let (sessions, labels) = collision_fixture();
        let pi = &sessions[0];
        let claude = &sessions[1];
        let sibling = &sessions[2];
        assert_eq!(pi.session_id, claude.session_id);
        assert_eq!(pi.worker_id, claude.worker_id);
        assert_ne!(pi.worker_id, sibling.worker_id);
        assert_ne!(session_choice_key(pi), session_choice_key(claude));
        assert_ne!(session_choice_key(pi), session_choice_key(sibling));
        assert_ne!(
            session_choice_label(&labels, pi, true, None),
            session_choice_label(&labels, claude, true, None)
        );
        let anchor_owner = |row: &RecordedSession, turn: Option<&str>| WorkAnchor {
            source: row.harness_id.clone(),
            session: row.session_id.clone(),
            worker: row.worker_id.clone(),
            turn: turn.map(str::to_owned),
        };
        assert_ne!(
            labels.owner_context(&anchor_owner(pi, Some("shared-turn"))),
            labels.owner_context(&anchor_owner(claude, Some("shared-turn")))
        );

        // A MarkReviewed success for worker-b must not mark selected worker-a.
        let mut workspace = Workspace::new();
        workspace.agents.catalog = Some(tests::catalog(sessions.clone()));
        workspace.agents.catalog_labels = labels;
        let mut page = tests::session_history_page(&["Review"]);
        page.snapshot.history_snapshot_id = pi.snapshot_id;
        workspace.history.push(HistoryView::new(
            HistorySelection::Session(pi.clone(), SessionView::Review),
            page,
        ));
        // Directly drive the typed response for the sibling session.
        workspace.pending = Some(Change::MarkReviewed(sibling.clone()));
        workspace.finish(Ok(WorkspaceResponse::ReviewSaved));
        let catalog = workspace.agents.catalog.as_ref().unwrap();
        assert!(
            catalog
                .sessions
                .iter()
                .find(|row| row.worker_id.as_deref() == Some("worker-b"))
                .unwrap()
                .reviewed
        );
        assert!(
            !catalog
                .sessions
                .iter()
                .find(|row| row.worker_id.as_deref() == Some("worker-a"))
                .unwrap()
                .reviewed
        );
        assert!(!matches!(
            &workspace.history[0].selection,
            HistorySelection::Session(row, _) if row.reviewed
        ));
    }

    #[test]
    fn equal_turn_ids_select_the_exact_worker_and_back_restores_origin() {
        let (sessions, labels) = collision_fixture();
        let pi = sessions[0].clone();
        let claude = sessions[1].clone();
        let turn_for = |row: &RecordedSession| RecordedTurn {
            harness_id: row.harness_id.clone(),
            session_id: row.session_id.clone(),
            worker_id: row.worker_id.clone(),
            turn_id: "shared-turn".into(),
            snapshot_id: row.snapshot_id,
            observed_at_unix_ns: row.updated_at_unix_ns,
            lifecycle: Some(("completed".into(), None)),
        };
        let mut workspace = Workspace::new();
        workspace.agents.catalog_labels = labels;
        let page = tests::session_history_page(&["Session overview"]);
        workspace.history.push(HistoryView::new(
            HistorySelection::Session(pi.clone(), SessionView::Overview),
            page,
        ));
        let (sender, _requests) = mpsc::channel();
        workspace.open(&sender, HistorySelection::Turn(turn_for(&claude)));
        let mut turn_page = tests::session_history_page(&["Turn detail"]);
        turn_page.snapshot.history_snapshot_id = claude.snapshot_id;
        workspace.finish(Ok(WorkspaceResponse::History(turn_page)));
        assert!(matches!(
            workspace.history.last().map(|view| &view.selection),
            Some(HistorySelection::Turn(turn))
                if turn.harness_id == claude.harness_id
                    && turn.worker_id == claude.worker_id
                    && turn.turn_id == "shared-turn"
        ));
        assert!(!workspace.key(&sender, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(matches!(
            workspace.history.last().map(|view| &view.selection),
            Some(HistorySelection::Session(row, SessionView::Overview))
                if row.harness_id == pi.harness_id
                    && row.worker_id == pi.worker_id
                    && row.turn_id == pi.turn_id
        ));
    }
}

#[cfg(test)]
mod status_line_tests {
    use super::*;

    #[test]
    fn home_status_line_merges_without_overlap_or_duplicate_sections() {
        let merged = merge_status_line(
            "Saved history only · R Refresh saved history",
            "All 2 runs · Partial history",
        );
        assert_eq!(
            merged,
            "Saved history only · R Refresh saved history · All 2 runs · Partial history"
        );
        let deduped = merge_status_line(
            "Saved history only · Partial history",
            "All 2 runs · Partial history · Saved history only",
        );
        assert_eq!(deduped, "Saved history only · Partial history · All 2 runs");
        assert!(ratatui::text::Span::raw(&merged).width() <= 80, "{merged}");
        let narrow = compose_home_status_line(
            "Saved history only · R Refresh saved history",
            "New items · R refresh · All 2 runs · Partial history",
            80,
        );
        assert!(narrow.contains("Partial history"), "{narrow}");
        assert!(
            ratatui::text::Span::raw(format!(" {narrow}")).width() <= 80,
            "{narrow}"
        );
        assert!(!narrow.contains("All 2 runs"), "{narrow}");
    }
}

#[cfg(test)]
mod decision_route_tests {
    use super::*;
    use crate::workspace::command_center::CatalogLabels;
    use agenturm_kernel::exception_candidates::ExceptionScope;

    fn route_fixture() -> (
        Workspace,
        RecordedSession,
        RecordedSession,
        mpsc::Sender<WorkspaceRequest>,
        mpsc::Receiver<WorkspaceRequest>,
    ) {
        let mut pi = tests::session("harness.pi", "shared-session", "completed", None);
        pi.worker_id = Some("worker-pi".into());
        pi.task_title = Some("Checkout review".into());
        pi.project_path = Some("/work/payments-web".into());
        pi.project_origin = Some(ProjectOrigin::NativeRecordedWorkspace);
        let mut codex = pi.clone();
        codex.harness_id = "harness.codex".into();
        codex.worker_id = Some("worker-codex".into());
        let mut labels = CatalogLabels::default();
        labels.update(&[pi.clone(), codex.clone()]);
        let mut workspace = Workspace::new();
        workspace.agents.catalog = Some(tests::catalog(vec![pi.clone(), codex.clone()]));
        workspace.agents.catalog_labels = labels;
        workspace.home.active = true;
        let (sender, receiver) = mpsc::channel();
        (workspace, pi, codex, sender, receiver)
    }

    #[test]
    fn decision_review_work_log_opens_exact_worker_and_back_restores_review_state() {
        let (mut workspace, pi, codex, sender, receiver) = route_fixture();
        // Give Decision Review state that must survive the trip to Work log.
        workspace.decision_review = Some(evidence_inbox::decision_review::test_marker_state());
        let target = evidence_inbox::decision_review::DecisionReviewWorkLogTarget {
            scope: ExceptionScope {
                source_id: ExtensionId::parse(&codex.harness_id).unwrap(),
                session_id: Some(codex.session_id.clone()),
                worker_id: codex.worker_id.clone(),
                turn_id: None,
            },
            evidence: Vec::new(),
            snapshot_id: None,
        };
        workspace.activate_decision_review(
            &sender,
            evidence_inbox::decision_review::DecisionReviewAction::OpenWorkLog {
                target: Box::new(target),
            },
        );
        let request = receiver.try_recv().expect("exact work-log request");
        assert!(matches!(
            request,
            WorkspaceRequest::History {
                selection: HistorySelection::Session(row, SessionView::Activity),
                ..
            } if row.harness_id == codex.harness_id
                && row.session_id == codex.session_id
                && row.worker_id == codex.worker_id
        ));
        let mut page = tests::session_history_page(&["Activity"]);
        page.initial_pane = Some(ExtensionId::parse("app.session-0").unwrap());
        workspace.finish(Ok(WorkspaceResponse::History(page)));
        assert!(matches!(
            workspace.history.last().map(|view| &view.selection),
            Some(HistorySelection::Session(row, SessionView::Activity))
                if row.worker_id == codex.worker_id
        ));
        assert!(workspace.decision_review.is_some());
        assert!(!workspace.dispatch_key(
            &sender,
            event::KeyEvent::new(event::KeyCode::Esc, event::KeyModifiers::NONE)
        ));
        assert!(workspace.history.is_empty());
        assert!(workspace.home.active);
        assert!(workspace.decision_review.is_some());
        assert_ne!(pi.worker_id, codex.worker_id);
    }

    #[test]
    fn decision_review_key_2_opens_work_log_without_roster_catalog_and_back_restores_review() {
        let (sender, receiver) = mpsc::channel();
        let mut workspace = Workspace::new();
        workspace.home.active = true;
        let scope = ExceptionScope {
            source_id: ExtensionId::parse("harness.pi").unwrap(),
            session_id: Some("shared-session".into()),
            worker_id: Some("worker-pi".into()),
            turn_id: None,
        };
        workspace.decision_review = Some(evidence_inbox::decision_review::test_work_log_state(
            scope,
            7.into(),
        ));
        let reduction =
            agenturm_kernel::exception_candidates::reduce_exception_candidates(&[], &[], false);
        let queue = evidence_inbox::InboxQueue::build(
            &reduction,
            &evidence_inbox::InboxCatalog::default(),
            &evidence_inbox::InboxRouteLookup::default(),
        );
        let input = evidence_inbox::decision_home::DecisionHomeInput::new(
            queue,
            evidence_inbox::InboxAvailability::Ready,
        );
        workspace.decision_home = Some(evidence_inbox::decision_home::DecisionHomePresenter::new(
            input,
        ));
        assert!(!workspace.dispatch_key(
            &sender,
            event::KeyEvent::new(event::KeyCode::Char('2'), event::KeyModifiers::NONE),
        ));
        let request = receiver.try_recv().expect("work log request");
        assert!(matches!(
            request,
            WorkspaceRequest::History {
                selection: HistorySelection::Session(row, SessionView::Activity),
                ..
            } if row.session_id == "shared-session"
                && row.worker_id.as_deref() == Some("worker-pi")
                && row.snapshot_id == 7.into()
        ));
        let mut page = tests::session_history_page(&["Activity"]);
        page.initial_pane =
            Some(agenturm_kernel::ExtensionId::parse("app.session-activity").unwrap());
        workspace.finish(Ok(WorkspaceResponse::History(page)));
        let screen = tests::workspace_text(&mut workspace, 120, 36);
        assert!(screen.contains("Activity"), "{screen}");
        assert!(!screen.contains("Decision review"), "{screen}");
        assert!(!workspace.dispatch_key(
            &sender,
            event::KeyEvent::new(event::KeyCode::Esc, event::KeyModifiers::NONE),
        ));
        assert!(workspace.history.is_empty());
        assert!(workspace.decision_review.is_some());
        assert!(workspace.home.active);
    }

    #[test]
    fn decision_review_work_log_stale_target_stays_local_not_global() {
        let (mut workspace, _pi, _codex, sender, receiver) = route_fixture();
        workspace.decision_review = Some(evidence_inbox::decision_review::test_marker_state());
        let target = evidence_inbox::decision_review::DecisionReviewWorkLogTarget {
            scope: ExceptionScope {
                source_id: ExtensionId::parse("harness.pi").unwrap(),
                session_id: Some("gone-session".into()),
                worker_id: None,
                turn_id: None,
            },
            evidence: Vec::new(),
            snapshot_id: None,
        };
        workspace.activate_decision_review(
            &sender,
            evidence_inbox::decision_review::DecisionReviewAction::OpenWorkLog {
                target: Box::new(target),
            },
        );
        assert!(receiver.try_recv().is_err());
        assert!(workspace.history.is_empty());
        assert!(workspace.decision_review.is_some());
        let message = workspace.message.clone().unwrap_or_default();
        assert!(
            message.contains("no longer on the loaded page"),
            "{message}"
        );
    }
}

#[cfg(test)]
mod workspace_overview_tests {
    use super::*;
    use crate::workspace::command_center::CatalogLabels;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn overview_fixture() -> (
        Workspace,
        mpsc::Sender<WorkspaceRequest>,
        mpsc::Receiver<WorkspaceRequest>,
    ) {
        let mut alpha = tests::session("harness.pi", "alpha-run", "waiting", None);
        alpha.task_title = Some("Checkout review".into());
        alpha.project_path = Some("/work/alpha/app".into());
        alpha.project_origin = Some(ProjectOrigin::NativeRecordedWorkspace);
        let request = tests::pending_request(&alpha);
        alpha.pending_requests.push(request);
        let mut beta = tests::session("harness.claude", "beta-run", "failed", None);
        beta.task_title = Some("Checkout review".into());
        beta.project_path = Some("/work/beta/app".into());
        beta.project_origin = Some(ProjectOrigin::NativeRecordedWorkspace);
        let mut quiet = tests::session("harness.codex", "quiet-run", "completed", None);
        quiet.task_title = Some("Quiet run".into());
        quiet.project_path = Some("/work/quiet/app".into());
        quiet.project_origin = Some(ProjectOrigin::NativeRecordedWorkspace);
        let mut labels = CatalogLabels::default();
        labels.update(&[alpha.clone(), beta.clone(), quiet.clone()]);
        let mut workspace = Workspace::new();
        workspace.agents.catalog = Some(tests::catalog(vec![alpha, beta, quiet]));
        workspace.agents.catalog_labels = labels;
        let mut page = tests::empty_history_page();
        page.initial_pane = None;
        workspace.history.push(HistoryView::new(
            HistorySelection::All(WorkspaceView::Overview),
            page,
        ));
        let (sender, receiver) = mpsc::channel();
        (workspace, sender, receiver)
    }

    #[test]
    fn workspace_overview_groups_by_project_and_links_exact_runs() {
        let (mut workspace, sender, receiver) = overview_fixture();
        let terminal = terminal_render(&mut workspace, 120, 36);
        assert!(terminal.contains("Workspace overview"), "{terminal}");
        assert!(terminal.contains("Needs you"), "{terminal}");
        assert!(terminal.contains("Failure"), "{terminal}");
        assert!(terminal.contains("alpha/app"), "{terminal}");
        assert!(terminal.contains("beta/app"), "{terminal}");
        assert!(!terminal.contains("Quiet run"), "{terminal}");
        assert!(!terminal.contains("Totals"), "{terminal}");
        assert!(!terminal.contains("Untitled"), "{terminal}");

        // First entry is the waiting run in alpha/app.
        assert!(!workspace.key(&sender, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
        assert!(matches!(
            receiver.try_recv(),
            Ok(WorkspaceRequest::History {
                selection: HistorySelection::Session(row, SessionView::Overview),
                ..
            }) if row.session_id == "alpha-run"
        ));
        let mut page = tests::session_history_page(&["Session overview"]);
        page.initial_pane = Some(ExtensionId::parse("app.session-0").unwrap());
        workspace.finish(Ok(WorkspaceResponse::History(page)));
        assert!(matches!(
            workspace.history.last().map(|view| &view.selection),
            Some(HistorySelection::Session(row, SessionView::Overview))
                if row.session_id == "alpha-run"
        ));
        // Back restores the overview; moving selects the other project's run.
        assert!(!workspace.key(&sender, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(matches!(
            workspace.history.last().map(|view| &view.selection),
            Some(HistorySelection::All(WorkspaceView::Overview))
        ));
        assert!(!workspace.key(&sender, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)));
        assert!(!workspace.key(&sender, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
        assert!(matches!(
            receiver.try_recv(),
            Ok(WorkspaceRequest::History {
                selection: HistorySelection::Session(row, SessionView::Overview),
                ..
            }) if row.session_id == "beta-run"
        ));
    }

    #[test]
    fn workspace_overview_stale_run_stays_local() {
        let (mut workspace, sender, receiver) = overview_fixture();
        workspace.agents.catalog = Some(tests::catalog(Vec::new()));
        assert!(!workspace.key(&sender, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
        assert!(receiver.try_recv().is_err());
        let message = workspace.message.clone().unwrap_or_default();
        assert!(message.contains("No run is listed"), "{message}");
    }

    fn terminal_render(workspace: &mut Workspace, width: u16, height: u16) -> String {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| draw_workspace(frame, workspace))
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }
}

#[cfg(test)]
mod ux34_activity_tests {
    use super::*;
    use crate::work_log::{WorkActor, WorkLogAction, WorkLogEntry, WorkLogEntryId, WorkLogResult};
    use crate::{EvidenceRow, EvidenceSpec};
    use agenturm_kernel::ObservationPosition;

    use super::tests::press;

    fn work_entry(
        sequence: u64,
        action: WorkLogAction,
        result: WorkLogResult,
        label: &str,
        operation: Option<&str>,
    ) -> WorkLogEntry {
        let observed_at_unix_ns = sequence * 1_000_000_000;
        WorkLogEntry {
            id: WorkLogEntryId {
                source_id: "harness.opencode".into(),
                session_id: "ses-activity".into(),
                worker_id: Some("worker-a".into()),
                turn_id: Some("turn-a".into()),
                operation_id: Some(format!("op-{sequence}")),
                invocation: ObservationPosition {
                    observed_at_unix_ns,
                    harness_id: "harness.opencode".into(),
                    event_id: format!("event-{sequence}"),
                    revision: 0,
                    snapshot_id: ReadSnapshot::from(7),
                },
                result: Some(ObservationPosition {
                    observed_at_unix_ns: observed_at_unix_ns + 500_000_000,
                    harness_id: "harness.opencode".into(),
                    event_id: format!("event-result-{sequence}"),
                    revision: 0,
                    snapshot_id: ReadSnapshot::from(7),
                }),
            },
            observed_at_unix_ns,
            actor: WorkActor::Worker {
                display_name: "worker-a".into(),
            },
            action,
            result,
            label: label.into(),
            operation: operation.map(str::to_owned),
            reported_files: None,
            group: None,
            target: Some("test".into()),
            command: None,
            directory: None,
            exit_code: None,
            duration_ns: None,
            mcp_server: None,
            mcp_tool: None,
            check_category: Some("test".into()),
            edit_counts: None,
            result_reason: None,
            detail: None,
        }
    }

    fn activity_table() -> crate::EvidenceTable {
        let entries = vec![
            work_entry(
                1,
                WorkLogAction::Command,
                WorkLogResult::Succeeded,
                "git status",
                Some("git status"),
            ),
            work_entry(
                2,
                WorkLogAction::Check,
                WorkLogResult::Failed,
                "cargo test · failed",
                Some("cargo test"),
            ),
            work_entry(
                3,
                WorkLogAction::FileOperation,
                WorkLogResult::Succeeded,
                "read",
                Some("read"),
            ),
        ];
        let spec = EvidenceSpec {
            title: "Work log",
            inspector: "Selected operation",
            columns: &[("Time", 3), ("Action", 6), ("Result", 2)],
            empty: "No recorded work on this page.",
        };
        let mut table = spec.table(
            entries
                .iter()
                .map(|entry| EvidenceRow {
                    cells: vec![
                        crate::work_log::clock_label(entry.observed_at_unix_ns),
                        entry.action_label(),
                        entry.result.label().into(),
                    ],
                    details: vec![MetricRow {
                        label: "Operation".into(),
                        value: entry.operation.clone().unwrap_or_default(),
                    }],
                })
                .collect(),
        );
        table.work_log = entries;
        table
    }

    fn activity_page() -> HistoryPage {
        let id = ExtensionId::parse("app.workspace-activity").unwrap();
        let mut page = tests::empty_history_page();
        page.snapshot = Snapshot {
            panes: BTreeMap::from([(
                id.clone(),
                agenturm_kernel::PaneModel {
                    title: "Work log".into(),
                    rows: Vec::new(),
                },
            )]),
            history_snapshot_id: ReadSnapshot::from(7),
            ..Snapshot::default()
        };
        page.history_identity = Some("activity-history".into());
        page.initial_pane = Some(id.clone());
        page.evidence_tables.insert(id, activity_table());
        page
    }

    fn prepared_activity(workspace: &mut Workspace) {
        let mut view = HistoryView::new(
            HistorySelection::All(WorkspaceView::Activity),
            activity_page(),
        );
        view.page.ui.set_viewport(120, 32);
        view.page.ui.scroll = 1;
        workspace.history.push(view);
    }

    #[test]
    fn activity_failed_outcome_n_navigates_to_exact_scope_and_back_restores_selection_and_detail() {
        let (sender, requests) = mpsc::channel();
        let mut workspace = Workspace::new();
        prepared_activity(&mut workspace);
        let screen = tests::workspace_text(&mut workspace, 120, 32);
        assert!(
            screen.contains("cargo test") && screen.contains("Failed"),
            "{screen}"
        );
        assert!(screen.contains("N failure evidence"), "{screen}");

        // Enter expands the selected failed operation detail. The detail has
        // exact identity and preserves its row; N is the second action to the
        // exact recorded failure scope.
        assert!(!press(&mut workspace, &sender, KeyCode::Enter));
        assert!(
            workspace
                .history
                .last()
                .unwrap()
                .page
                .ui
                .evidence_inspection
                .is_some()
        );
        let detail = tests::workspace_text(&mut workspace, 120, 32);
        assert!(detail.contains("N failure evidence"), "{detail}");
        assert!(!press(&mut workspace, &sender, KeyCode::Char('N')));
        let request = requests.try_recv().expect("failure evidence request");
        let WorkspaceRequest::Work(WorkCommand::Investigate(read)) = request else {
            panic!("expected scoped failure investigation");
        };
        assert_eq!(read.kind, InvestigationKind::Failures);
        assert_eq!(
            read.owner,
            Some(WorkAnchor {
                source: "harness.opencode".into(),
                session: "ses-activity".into(),
                worker: Some("worker-a".into()),
                turn: Some("turn-a".into()),
            })
        );
        assert_eq!(read.snapshot_id, Some(ReadSnapshot::from(7)));
        assert_eq!(read.history_identity.as_deref(), Some("activity-history"));
        assert!(read.selected_history.is_some());

        workspace.finish(Ok(WorkspaceResponse::Work(WorkResult::Investigation(
            Box::new(InvestigationPage {
                rows: vec![InvestigationMatch {
                    position: ObservationPosition {
                        observed_at_unix_ns: 2_500_000_000,
                        harness_id: "harness.opencode".into(),
                        event_id: "event-result-2".into(),
                        revision: 0,
                        snapshot_id: ReadSnapshot::from(7),
                    },
                    session: Some("ses-activity".into()),
                    turn: Some("turn-a".into()),
                    worker: Some("worker-a".into()),
                    operation: Some("op-2".into()),
                    label: "Check failed",
                    action: Some("cargo test".into()),
                    source_reference: None,
                }],
                history_identity: Some("activity-history".into()),
                snapshot_id: ReadSnapshot::from(7),
                inspected: 0,
                verified: None,
                unavailable: 0,
                next_cursor: None,
                failure_mode: None,
                failure_incidents: Vec::new(),
            }),
        ))));
        assert!(workspace.investigation.is_some());
        let failure_screen = tests::workspace_text(&mut workspace, 120, 32);
        assert!(failure_screen.contains("cargo test"), "{failure_screen}");
        assert!(workspace.history.len() == 1);

        // Esc returns to the same expanded Activity row and scroll.
        assert!(!press(&mut workspace, &sender, KeyCode::Esc));
        assert!(workspace.investigation.is_none());
        let view = workspace.history.last().unwrap();
        assert_eq!(view.page.ui.scroll, 1);
        assert!(view.page.ui.evidence_inspection.is_some());
        assert_eq!(view.page.ui.selected_title(), Some("Work log"));
        // Esc again collapses detail without moving selection or scroll.
        assert!(!press(&mut workspace, &sender, KeyCode::Esc));
        let view = workspace.history.last().unwrap();
        assert!(view.page.ui.evidence_inspection.is_none());
        assert_eq!(view.page.ui.scroll, 1);
        let selected = view
            .page
            .ui
            .selected_evidence()
            .unwrap()
            .work_log
            .get(view.page.ui.evidence_actual_row().unwrap())
            .unwrap();
        assert_eq!(selected.result, WorkLogResult::Failed);
        assert_eq!(selected.operation.as_deref(), Some("cargo test"));
    }

    #[test]
    fn switching_inspector_tabs_restores_activity_selection_and_scroll() {
        let session = tests::session("harness.opencode", "ses-scroll", "completed", None);
        let activity_id = ExtensionId::parse("app.session-activity").unwrap();
        let usage_id = ExtensionId::parse("app.session-usage").unwrap();
        let mut page = tests::empty_history_page();
        page.snapshot = Snapshot {
            panes: BTreeMap::from([
                (
                    activity_id.clone(),
                    agenturm_kernel::PaneModel {
                        title: "Work log".into(),
                        rows: Vec::new(),
                    },
                ),
                (
                    usage_id.clone(),
                    agenturm_kernel::PaneModel {
                        title: "Usage".into(),
                        rows: vec![MetricRow {
                            label: "Tokens".into(),
                            value: "1".into(),
                        }],
                    },
                ),
            ]),
            ..Snapshot::default()
        };
        page.features.inspector_panes = Box::new([
            (SessionView::Activity, activity_id.clone()),
            (SessionView::Usage, usage_id),
        ]);
        page.initial_pane = Some(activity_id.clone());
        page.evidence_tables.insert(activity_id, activity_table());
        let mut workspace = Workspace::new();
        let mut view = HistoryView::new(
            HistorySelection::Session(session, SessionView::Activity),
            page,
        );
        view.page.ui.set_viewport(120, 32);
        view.page.ui.scroll = 1;
        workspace.history.push(view);
        let (sender, requests) = mpsc::channel();

        // Tab moves to Usage; BackTab returns to Activity at the same row.
        assert!(!press(&mut workspace, &sender, KeyCode::Tab));
        let usage = workspace.history.last().unwrap();
        assert!(matches!(
            usage.selection,
            HistorySelection::Session(_, SessionView::Usage)
        ));
        assert_eq!(usage.page.ui.selected_title(), Some("Usage"));
        assert!(!press(&mut workspace, &sender, KeyCode::BackTab));
        let activity = workspace.history.last().unwrap();
        assert!(matches!(
            activity.selection,
            HistorySelection::Session(_, SessionView::Activity)
        ));
        assert_eq!(activity.page.ui.selected_title(), Some("Work log"));
        assert_eq!(activity.page.ui.scroll, 1);
        let selected = activity
            .page
            .ui
            .selected_evidence()
            .unwrap()
            .work_log
            .get(activity.page.ui.evidence_actual_row().unwrap())
            .unwrap();
        assert_eq!(selected.operation.as_deref(), Some("cargo test"));
        assert!(requests.try_recv().is_err());
    }
}
