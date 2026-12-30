//! Off-thread, generation-fenced reads for the opt-in decision Home surface.
//!
//! This module reuses the bounded inbox page sources (`HistoryReader`,
//! `roster_refresh`, and the existing session-summary/capture-quality
//! projections) without adding provider-specific branches. The initial page
//! keeps the existing 24-session / 500-observation bounds, and exposes both
//! continuation and truncation so a 25th session is reachable and a 501st
//! event is disclosed rather than silently omitted.
//!
//! All database work runs either on the dedicated loader worker or - when the
//! integration owner prefers the existing app reader lane - inside the
//! caller-supplied off-thread reader. `DecisionLoader::submit`,
//! `try_response`, `queued_request_count`, and `DecisionHomeState::accept`
//! never touch a store. Each worker keeps one active job and at most one
//! coalesced replacement queued; a newer requested intent cancels every older
//! job token. Responses carry the exact request generation, source scope,
//! filter, owner, page cursor and snapshot so late work is rejected instead of
//! replacing newer Home state.

#![allow(dead_code)] // Wired into the workspace by the integration owner.
#![allow(clippy::result_large_err)] // Bounded DecisionFailure is part of the loader contract.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Instant;

use agenturm_kernel::evidence_contracts::CaptureCoverage;
use agenturm_kernel::exception_candidates::reduce_exception_candidates;
use agenturm_kernel::work_summary::WorkSummary;
use agenturm_kernel::{
    Observation, ObservationPage, ObservationPosition, ObservationQuery, ReadSnapshot, Snapshot,
};
use agenturm_store::{SessionPosition, SessionQuery, Store};
use agenturm_ui::RecordedSession;
use agenturm_ui::evidence_inbox::{
    InboxAvailability, InboxCatalog, InboxFilter, InboxOwner, InboxOwnerKey, InboxRouteLookup,
    InboxState,
};

use crate::evidence_inbox_page::{INBOX_OBSERVATION_LIMIT, MAX_INBOX_SESSIONS};
use crate::roster_refresh;
use crate::session_evidence::capture_quality::{CaptureDiagnostics, project_capture_quality};
use crate::session_evidence::summary::project_session_summary;
use crate::{HistoryReader, basic_session_catalog, enrich_session_catalog};

/// Preserved initial Home session bound (matches the existing inbox page).
pub(crate) const DECISION_SESSION_PAGE_LIMIT: usize = MAX_INBOX_SESSIONS;
/// Preserved per-session observation bound (matches the existing inbox page).
pub(crate) const DECISION_OBSERVATION_PAGE_LIMIT: usize = INBOX_OBSERVATION_LIMIT;

/// Exact provider/source scope for a Home read. No provider-name branching is
/// performed: the source id is only passed to the existing store query filter.
#[derive(Clone, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum DecisionSourceScope {
    #[default]
    All,
    One(String),
}

impl DecisionSourceScope {
    pub(crate) fn harness_id(&self) -> Option<&str> {
        match self {
            Self::All => None,
            Self::One(source_id) => Some(source_id),
        }
    }
}

/// Opaque snapshot-pinned continuation after the last session of a page.
/// `source` fences the cursor to the source scope that produced it, and
/// `position.snapshot_id` fences the continuation to one history snapshot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DecisionSessionCursor {
    pub source: DecisionSourceScope,
    pub position: SessionPosition,
    pub history_identity: Option<String>,
}

impl DecisionSessionCursor {
    pub(crate) fn snapshot_id(&self) -> ReadSnapshot {
        self.position.snapshot_id
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum DecisionPageRequest {
    #[default]
    Newest,
    AfterSessions(DecisionSessionCursor),
}

impl DecisionPageRequest {
    pub(crate) fn is_continuation(&self) -> bool {
        matches!(self, Self::AfterSessions(_))
    }

    pub(crate) fn continuation_snapshot(&self) -> Option<ReadSnapshot> {
        match self {
            Self::Newest => None,
            Self::AfterSessions(cursor) => Some(cursor.snapshot_id()),
        }
    }
}

/// Generation-fenced Home intent. Owner, filter and source are echoed on the
/// response even when the backing page load only depends on source and page;
/// a late response for another owner/filter/source can never be applied.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct DecisionRequestKey {
    pub generation: u64,
    pub source: DecisionSourceScope,
    pub filter: InboxFilter,
    pub owner: Option<InboxOwnerKey>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DecisionRequest {
    pub key: DecisionRequestKey,
    pub page: DecisionPageRequest,
}

impl DecisionRequest {
    pub(crate) fn key(&self) -> &DecisionRequestKey {
        &self.key
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum DecisionFailureKind {
    SourceReadFailed,
    SnapshotDrift {
        expected: Option<ReadSnapshot>,
        found: Option<ReadSnapshot>,
    },
    ContinuationMismatch,
    Cancelled,
}

/// Safe failure record. `source_id` is an internal routing identity only;
/// ordinary views should render `message` and, when available, `runtime`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DecisionFailure {
    pub kind: DecisionFailureKind,
    pub source_id: Option<String>,
    pub runtime: Option<String>,
    pub message: String,
}

impl DecisionFailure {
    fn source_read(source_id: Option<String>, runtime: Option<String>) -> Self {
        Self {
            kind: DecisionFailureKind::SourceReadFailed,
            source_id,
            runtime,
            message: "Saved history source could not be read.".into(),
        }
    }

    fn snapshot_drift(
        expected: Option<ReadSnapshot>,
        found: Option<ReadSnapshot>,
        source_id: Option<String>,
        runtime: Option<String>,
    ) -> Self {
        Self {
            kind: DecisionFailureKind::SnapshotDrift { expected, found },
            source_id,
            runtime,
            message: "History changed while paging; refresh Home.".into(),
        }
    }

    fn continuation_mismatch(source_id: Option<String>) -> Self {
        Self {
            kind: DecisionFailureKind::ContinuationMismatch,
            source_id,
            runtime: None,
            message: "History page cursor does not match the selected source.".into(),
        }
    }

    fn cancelled(source_id: Option<String>) -> Self {
        Self {
            kind: DecisionFailureKind::Cancelled,
            source_id,
            runtime: None,
            message: "History read cancelled.".into(),
        }
    }

    pub(crate) fn is_snapshot_drift(&self) -> bool {
        matches!(self.kind, DecisionFailureKind::SnapshotDrift { .. })
    }
}

/// Explicit observation-page disclosure for one session owner. `loaded` is at
/// most `limit` (500); `has_more` and `next` disclose any omitted older event
/// (for example the 501st event) without silently presenting the page as
/// complete.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DecisionObservationCursor {
    pub owner: InboxOwnerKey,
    pub snapshot_id: ReadSnapshot,
    pub before: ObservationPosition,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DecisionObservationWindow {
    pub owner: InboxOwnerKey,
    pub loaded: usize,
    pub limit: usize,
    pub has_more: bool,
    pub next: Option<DecisionObservationCursor>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DecisionPage {
    pub state: InboxState,
    pub snapshot_id: ReadSnapshot,
    pub history_identity: Option<String>,
    pub sessions_loaded: usize,
    pub sessions_limit: usize,
    pub sessions_truncated: bool,
    pub next_sessions: Option<DecisionSessionCursor>,
    pub observation_windows: Vec<DecisionObservationWindow>,
    pub observations_truncated: bool,
    pub source_failures: Vec<DecisionFailure>,
}

impl DecisionPage {
    pub(crate) fn has_more_sessions(&self) -> bool {
        self.next_sessions.is_some()
    }

    pub(crate) fn has_more_observations(&self) -> bool {
        self.observations_truncated
            || self
                .observation_windows
                .iter()
                .any(|window| window.has_more)
    }

    pub(crate) fn observation_window(
        &self,
        owner: &InboxOwnerKey,
    ) -> Option<&DecisionObservationWindow> {
        self.observation_windows
            .iter()
            .find(|window| &window.owner == owner)
    }

    pub(crate) fn is_partial(&self) -> bool {
        self.has_more_sessions() || self.has_more_observations() || !self.source_failures.is_empty()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[allow(clippy::large_enum_variant)] // Page/failure outcomes are transient request results.
pub(crate) enum DecisionOutcome {
    Ready(DecisionPage),
    Failed(DecisionFailure),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DecisionResponse {
    pub request: DecisionRequest,
    pub outcome: DecisionOutcome,
}

impl DecisionResponse {
    pub(crate) fn key(&self) -> &DecisionRequestKey {
        &self.request.key
    }

    pub(crate) fn page(&self) -> Option<&DecisionPage> {
        match &self.outcome {
            DecisionOutcome::Ready(page) => Some(page),
            DecisionOutcome::Failed(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DecisionStaleRejection {
    ChangedGeneration,
    DifferentSource,
    ChangedFilter,
    DifferentOwner,
    SnapshotDrift,
}

impl DecisionStaleRejection {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::ChangedGeneration => {
                "Late Home response for an older request ignored; current view unchanged."
            }
            Self::DifferentSource => {
                "Late Home response for another source ignored; current view unchanged."
            }
            Self::ChangedFilter => {
                "Late Home response for another filter ignored; current view unchanged."
            }
            Self::DifferentOwner => {
                "Late Home response for another owner ignored; current view unchanged."
            }
            Self::SnapshotDrift => {
                "Home page snapshot changed while paging; refresh Home instead of mixing snapshots."
            }
        }
    }
}

/// UI-side generation/source/filter/owner fence and last accepted page.
/// `accept` performs no I/O and never lets a late response overwrite newer
/// state.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct DecisionHomeState {
    key: DecisionRequestKey,
    page: Option<DecisionPage>,
    failure: Option<DecisionFailure>,
    loading: bool,
    last_rejection: Option<DecisionStaleRejection>,
}

impl DecisionHomeState {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn key(&self) -> &DecisionRequestKey {
        &self.key
    }

    pub(crate) fn page(&self) -> Option<&DecisionPage> {
        self.page.as_ref()
    }

    pub(crate) fn failure(&self) -> Option<&DecisionFailure> {
        self.failure.as_ref()
    }

    pub(crate) fn loading(&self) -> bool {
        self.loading
    }

    pub(crate) fn last_rejection(&self) -> Option<DecisionStaleRejection> {
        self.last_rejection
    }

    fn next_generation(&mut self) -> u64 {
        self.key.generation = self.key.generation.wrapping_add(1);
        if self.key.generation == 0 {
            self.key.generation = 1;
        }
        self.key.generation
    }

    /// Start a read for the current source/filter/owner. The previous page is
    /// kept displayed while loading; only an accepted response replaces it.
    pub(crate) fn begin(&mut self, page: DecisionPageRequest) -> DecisionRequest {
        self.next_generation();
        self.loading = true;
        self.failure = None;
        self.last_rejection = None;
        DecisionRequest {
            key: self.key.clone(),
            page,
        }
    }

    /// Change the client-side category filter. The currently accepted page is
    /// refiltered immediately and any in-flight response for the old filter is
    /// fenced out by the new generation and echoed filter.
    pub(crate) fn set_filter(&mut self, filter: InboxFilter) {
        if self.key.filter == filter {
            return;
        }
        self.key.filter = filter;
        self.next_generation();
        self.loading = false;
        self.last_rejection = None;
        if let Some(page) = &mut self.page {
            page.state.set_filter(filter);
        }
    }

    /// Change the selected exact owner. Selection is local; it still fences
    /// late detail/page responses so they can never appear under a new owner.
    pub(crate) fn select_owner(&mut self, owner: Option<InboxOwnerKey>) {
        if self.key.owner == owner {
            return;
        }
        self.key.owner = owner;
        self.next_generation();
        self.loading = false;
        self.last_rejection = None;
    }

    /// Change the exact source scope. Rows from the previous source are
    /// cleared so the caller must issue a new `Newest` request.
    pub(crate) fn select_source(&mut self, source: DecisionSourceScope) {
        if self.key.source == source {
            return;
        }
        self.key.source = source;
        self.next_generation();
        self.loading = false;
        self.last_rejection = None;
        self.page = None;
        self.failure = None;
    }

    fn reject(&mut self, rejection: DecisionStaleRejection) -> Result<(), DecisionStaleRejection> {
        self.last_rejection = Some(rejection);
        Err(rejection)
    }

    /// Accept a response only if its generation, source, filter, owner and
    /// snapshot still match the live state.
    pub(crate) fn accept(
        &mut self,
        response: DecisionResponse,
    ) -> Result<(), DecisionStaleRejection> {
        let key = &response.request.key;
        if key.generation != self.key.generation {
            return self.reject(DecisionStaleRejection::ChangedGeneration);
        }
        if key.source != self.key.source {
            return self.reject(DecisionStaleRejection::DifferentSource);
        }
        if key.filter != self.key.filter {
            return self.reject(DecisionStaleRejection::ChangedFilter);
        }
        if key.owner != self.key.owner {
            return self.reject(DecisionStaleRejection::DifferentOwner);
        }
        if let DecisionOutcome::Ready(page) = &response.outcome {
            if let DecisionPageRequest::AfterSessions(cursor) = &response.request.page {
                let expected = cursor.snapshot_id();
                if page.snapshot_id != expected
                    || self
                        .page
                        .as_ref()
                        .is_some_and(|existing| existing.snapshot_id != expected)
                {
                    return self.reject(DecisionStaleRejection::SnapshotDrift);
                }
            }
            if let Some(existing) = &self.page
                && existing.snapshot_id.incarnation() == page.snapshot_id.incarnation()
                && page.snapshot_id.watermark() < existing.snapshot_id.watermark()
            {
                return self.reject(DecisionStaleRejection::SnapshotDrift);
            }
        }
        match response.outcome {
            DecisionOutcome::Ready(page) => {
                self.page = Some(page);
                self.failure = None;
            }
            DecisionOutcome::Failed(failure) => {
                self.failure = Some(failure);
            }
        }
        self.loading = false;
        self.last_rejection = None;
        Ok(())
    }
}

struct DecisionJob {
    request: DecisionRequest,
    cancelled: Arc<AtomicBool>,
}

#[derive(Default)]
struct DecisionMailbox {
    waiting: Option<DecisionJob>,
    closed: bool,
}

type DecisionLoad =
    dyn FnMut(DecisionRequest, Arc<AtomicBool>) -> Option<DecisionOutcome> + Send + 'static;

/// Bounded, latest-intent loader. The mailbox holds one active job and one
/// queued replacement; the result slot holds at most one latest completion.
/// Submitting a request cancels all older job tokens (and therefore their
/// `with_read_cancellation` reads) and replaces any not-yet-started job.
pub(crate) struct DecisionLoader {
    mailbox: Arc<(Mutex<DecisionMailbox>, Condvar)>,
    results: Arc<Mutex<Option<DecisionResponse>>>,
    current_cancel: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl DecisionLoader {
    /// Spawn the loader for saved history at `db`. Store opens, revision
    /// probes, cursor reads, observation queries and projections all run on
    /// the worker thread.
    pub(crate) fn spawn_history(db: PathBuf) -> Result<Self, String> {
        let mut worker = HistoryWorker::new(db);
        Self::spawn_with(move |request, cancel| worker.load(request, cancel))
            .map_err(|error| format!("Start decision loader failed: {error}"))
    }

    pub(crate) fn spawn_with<F>(mut load: F) -> std::io::Result<Self>
    where
        F: FnMut(DecisionRequest, Arc<AtomicBool>) -> Option<DecisionOutcome> + Send + 'static,
    {
        let mailbox = Arc::new((Mutex::new(DecisionMailbox::default()), Condvar::new()));
        let results = Arc::new(Mutex::new(None));
        let worker_mailbox = Arc::clone(&mailbox);
        let worker_results = Arc::clone(&results);
        let worker = std::thread::Builder::new()
            .name("agenturm-decision-loader".into())
            .spawn(move || {
                loop {
                    let job = {
                        let (lock, ready) = &*worker_mailbox;
                        let mut mailbox = lock.lock().unwrap();
                        while mailbox.waiting.is_none() && !mailbox.closed {
                            mailbox = ready.wait(mailbox).unwrap();
                        }
                        if mailbox.closed {
                            break;
                        }
                        mailbox.waiting.take().unwrap()
                    };
                    if job.cancelled.load(Ordering::Acquire) {
                        continue;
                    }
                    let outcome = load(job.request.clone(), Arc::clone(&job.cancelled));
                    if job.cancelled.load(Ordering::Acquire) {
                        continue;
                    }
                    if let Some(outcome) = outcome {
                        let response = DecisionResponse {
                            request: job.request,
                            outcome,
                        };
                        if let Ok(mut slot) = worker_results.lock() {
                            *slot = Some(response);
                        }
                    }
                }
            })?;
        Ok(Self {
            mailbox,
            results,
            current_cancel: Arc::new(AtomicBool::new(false)),
            worker: Some(worker),
        })
    }

    /// Enqueue a request as the newest intent, canceling any older active or
    /// queued job and coalescing all pending refreshes into this one slot.
    pub(crate) fn submit(&mut self, request: DecisionRequest) {
        self.current_cancel.store(true, Ordering::Release);
        let cancelled = Arc::new(AtomicBool::new(false));
        self.current_cancel = Arc::clone(&cancelled);
        let (lock, ready) = &*self.mailbox;
        if let Ok(mut mailbox) = lock.lock() {
            if let Some(previous) = mailbox.waiting.take() {
                previous.cancelled.store(true, Ordering::Release);
            }
            mailbox.waiting = Some(DecisionJob { request, cancelled });
            ready.notify_one();
        }
    }

    /// Cancel the current active/queued intent without enqueuing another.
    pub(crate) fn cancel_current(&mut self) {
        self.current_cancel.store(true, Ordering::Release);
        let (lock, ready) = &*self.mailbox;
        if let Ok(mut mailbox) = lock.lock() {
            if let Some(previous) = mailbox.waiting.take() {
                previous.cancelled.store(true, Ordering::Release);
            }
            ready.notify_one();
        }
    }

    /// Non-blocking per-frame poll. Takes the latest completion, if any; it
    /// performs no database or history work.
    pub(crate) fn try_response(&self) -> Option<DecisionResponse> {
        self.results.lock().ok().and_then(|mut slot| slot.take())
    }

    /// Poll one completion and apply it through the generation/source/filter/
    /// owner/snapshot fence. `None` means no completion is ready this frame.
    pub(crate) fn poll_into(
        &self,
        state: &mut DecisionHomeState,
    ) -> Option<Result<(), DecisionStaleRejection>> {
        self.try_response().map(|response| state.accept(response))
    }

    /// Bounded queue observation for diagnostics/tests: 0 or 1 waiting job.
    pub(crate) fn queued_request_count(&self) -> usize {
        self.mailbox
            .0
            .lock()
            .map(|mailbox| usize::from(mailbox.waiting.is_some()))
            .unwrap_or(0)
    }

    pub(crate) fn result_pending(&self) -> bool {
        self.results
            .lock()
            .map(|slot| slot.is_some())
            .unwrap_or(false)
    }
}

impl Drop for DecisionLoader {
    fn drop(&mut self) {
        self.current_cancel.store(true, Ordering::Release);
        let (lock, ready) = &*self.mailbox;
        if let Ok(mut mailbox) = lock.lock() {
            mailbox.closed = true;
            if let Some(job) = mailbox.waiting.take() {
                job.cancelled.store(true, Ordering::Release);
            }
        }
        ready.notify_one();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct DecisionCache {
    source: DecisionSourceScope,
    page: DecisionPage,
}

struct HistoryWorker {
    db: PathBuf,
    store: Option<Store>,
    database: Option<roster_refresh::DatabaseStamp>,
    revision: Option<(roster_refresh::Revision, Instant)>,
    cached: Option<DecisionCache>,
}

impl HistoryWorker {
    fn new(db: PathBuf) -> Self {
        Self {
            db,
            store: None,
            database: None,
            revision: None,
            cached: None,
        }
    }

    fn open_store(&mut self) -> Result<(), DecisionFailure> {
        let current_database = roster_refresh::database_stamp(&self.db);
        if self.store.is_none() || self.database != current_database {
            self.store = None;
            self.database = None;
            self.revision = None;
            self.cached = None;
            match Store::open_read_only(&self.db) {
                Ok(store) => {
                    self.store = Some(store);
                    self.database = current_database;
                }
                Err(_) => return Err(DecisionFailure::source_read(None, None)),
            }
        }
        Ok(())
    }

    fn load(
        &mut self,
        request: DecisionRequest,
        cancel: Arc<AtomicBool>,
    ) -> Option<DecisionOutcome> {
        if cancel.load(Ordering::Acquire) {
            return None;
        }
        if let Err(failure) = self.open_store() {
            return Some(DecisionOutcome::Failed(failure));
        }
        let db = self.db.clone();
        let (outcome, revision) = {
            let store = self.store.as_ref().expect("history opened");
            let revision = roster_refresh::Revision::read(store, &db, None);
            if request.page == DecisionPageRequest::Newest
                && self
                    .cached
                    .as_ref()
                    .is_some_and(|cached| cached.source == request.key.source)
                && roster_refresh::unchanged(&self.revision, revision.as_ref())
            {
                let mut page = self.cached.as_ref().expect("cached page").page.clone();
                page.state.set_filter(request.key.filter);
                return Some(DecisionOutcome::Ready(page));
            }
            let cancel_read = Arc::clone(&cancel);
            let outcome = store.with_read_cancellation(cancel_read, |store| {
                load_decision_outcome(store, &db, &request, cancel.as_ref())
            });
            (outcome, revision)
        };
        if cancel.load(Ordering::Acquire) {
            return None;
        }
        if request.page == DecisionPageRequest::Newest {
            match &outcome {
                DecisionOutcome::Ready(page) if page.source_failures.is_empty() => {
                    self.revision = revision.map(|revision| (revision, Instant::now()));
                    self.cached = Some(DecisionCache {
                        source: request.key.source.clone(),
                        page: page.clone(),
                    });
                }
                _ => {
                    self.revision = None;
                    self.cached = None;
                }
            }
        }
        Some(outcome)
    }
}

/// Synchronous bounded read usable from the existing app reader lane. The
/// caller must invoke it off the input/render thread and pass the request's
/// cancellation flag; the worker path in this module already does both.
pub(crate) fn load_decision_outcome(
    store: &impl HistoryReader,
    db: &Path,
    request: &DecisionRequest,
    cancel: &AtomicBool,
) -> DecisionOutcome {
    if cancel.load(Ordering::Acquire) {
        return DecisionOutcome::Failed(DecisionFailure::cancelled(None));
    }
    let source_id = request.key.source.harness_id().map(str::to_owned);
    let mut page = match &request.page {
        DecisionPageRequest::Newest => {
            let mut query = SessionQuery::latest(DECISION_SESSION_PAGE_LIMIT);
            query.harness_id = source_id.clone();
            match store.query_roster_sessions(&query) {
                Ok(page) => page,
                Err(error) => {
                    return DecisionOutcome::Failed(page_read_failure(&error, source_id, None));
                }
            }
        }
        DecisionPageRequest::AfterSessions(cursor) => {
            if cursor.source != request.key.source {
                return DecisionOutcome::Failed(DecisionFailure::continuation_mismatch(source_id));
            }
            let expected = cursor.snapshot_id();
            let mut query = SessionQuery::latest(DECISION_SESSION_PAGE_LIMIT);
            query.harness_id = source_id.clone();
            query.before = Some(cursor.position.clone());
            query.snapshot_id = Some(expected);
            match store.query_roster_sessions(&query) {
                Ok(page) => {
                    if page.snapshot_id != expected {
                        return DecisionOutcome::Failed(DecisionFailure::snapshot_drift(
                            Some(expected),
                            Some(page.snapshot_id),
                            source_id,
                            None,
                        ));
                    }
                    page
                }
                Err(error) => {
                    return DecisionOutcome::Failed(page_read_failure(
                        &error,
                        source_id,
                        Some(expected),
                    ));
                }
            }
        }
    };
    if let Some(next) = &page.next_before
        && next.snapshot_id != page.snapshot_id
    {
        return DecisionOutcome::Failed(DecisionFailure::snapshot_drift(
            Some(page.snapshot_id),
            Some(next.snapshot_id),
            source_id,
            None,
        ));
    }
    if cancel.load(Ordering::Acquire) {
        return DecisionOutcome::Failed(DecisionFailure::cancelled(source_id));
    }
    let snapshot_id = page.snapshot_id;
    let history_identity = store.workspace_history_identity();
    let mut catalog = basic_session_catalog(store, &page);
    enrich_session_catalog(store, db, &mut page, &mut catalog, false, None);
    if cancel.load(Ordering::Acquire) {
        return DecisionOutcome::Failed(DecisionFailure::cancelled(source_id));
    }
    let sessions_truncated_by_bound = catalog.sessions.len() > DECISION_SESSION_PAGE_LIMIT;
    let next_sessions = page
        .next_before
        .as_ref()
        .map(|position| DecisionSessionCursor {
            source: request.key.source.clone(),
            position: position.clone(),
            history_identity: history_identity.clone(),
        });
    let sessions: Vec<RecordedSession> = catalog
        .sessions
        .iter()
        .take(DECISION_SESSION_PAGE_LIMIT)
        .cloned()
        .collect();
    if cancel.load(Ordering::Acquire) {
        return DecisionOutcome::Failed(DecisionFailure::cancelled(source_id));
    }
    let (evidence, failures) =
        match collect_session_observations(&sessions, snapshot_id, cancel, |row, snapshot| {
            read_session_observations(store, row, snapshot)
        }) {
            Ok(result) => result,
            Err(failure) => return DecisionOutcome::Failed(failure),
        };
    let page = assemble_decision_page(
        &sessions,
        evidence,
        failures,
        snapshot_id,
        history_identity,
        next_sessions,
        sessions_truncated_by_bound,
        request.key.filter,
    );
    DecisionOutcome::Ready(page)
}

fn read_session_observations(
    store: &impl HistoryReader,
    row: &RecordedSession,
    snapshot_id: ReadSnapshot,
) -> Result<ObservationPage, String> {
    let query = ObservationQuery {
        harness_id: Some(row.harness_id.clone()),
        session_id: Some(row.session_id.clone()),
        before: None,
        snapshot_id: Some(snapshot_id),
        limit: DECISION_OBSERVATION_PAGE_LIMIT,
    };
    match store.query_review_history(&query, None, None) {
        Ok(Some(page)) => Ok(page),
        Ok(None) => store.query_observations(&query),
        Err(error) => Err(error),
    }
}

struct DecisionSessionEvidence {
    row: RecordedSession,
    observations: ObservationPage,
}

/// Read bounded per-session observation pages with per-source failure
/// isolation. A snapshot mismatch aborts the whole page (never mix snapshots);
/// an ordinary source read failure is recorded once for that source and the
/// remaining sessions from that source are skipped while other sources load.
fn collect_session_observations(
    sessions: &[RecordedSession],
    snapshot_id: ReadSnapshot,
    cancel: &AtomicBool,
    mut read: impl FnMut(&RecordedSession, ReadSnapshot) -> Result<ObservationPage, String>,
) -> Result<(Vec<DecisionSessionEvidence>, Vec<DecisionFailure>), DecisionFailure> {
    let mut evidence = Vec::new();
    let mut failures = BTreeMap::<String, DecisionFailure>::new();
    for row in sessions {
        if cancel.load(Ordering::Acquire) {
            return Err(DecisionFailure::cancelled(None));
        }
        if failures.contains_key(&row.harness_id) {
            continue;
        }
        match read(row, snapshot_id) {
            Ok(page) => {
                if page.snapshot_id != snapshot_id {
                    return Err(DecisionFailure::snapshot_drift(
                        Some(snapshot_id),
                        Some(page.snapshot_id),
                        Some(row.harness_id.clone()),
                        Some(row.provider_label().to_owned()),
                    ));
                }
                evidence.push(DecisionSessionEvidence {
                    row: row.clone(),
                    observations: page,
                });
            }
            Err(error) if is_snapshot_error(&error) => {
                return Err(DecisionFailure::snapshot_drift(
                    Some(snapshot_id),
                    None,
                    Some(row.harness_id.clone()),
                    Some(row.provider_label().to_owned()),
                ));
            }
            Err(_) => {
                failures.insert(
                    row.harness_id.clone(),
                    DecisionFailure::source_read(
                        Some(row.harness_id.clone()),
                        Some(row.provider_label().to_owned()),
                    ),
                );
            }
        }
    }
    Ok((evidence, failures.into_values().collect()))
}

#[allow(clippy::too_many_arguments)] // Bounded page assembly inputs stay explicit.
fn assemble_decision_page(
    sessions: &[RecordedSession],
    evidence: Vec<DecisionSessionEvidence>,
    source_failures: Vec<DecisionFailure>,
    snapshot_id: ReadSnapshot,
    history_identity: Option<String>,
    next_sessions: Option<DecisionSessionCursor>,
    sessions_truncated_by_bound: bool,
    filter: InboxFilter,
) -> DecisionPage {
    let sessions_truncated = sessions_truncated_by_bound || next_sessions.is_some();
    let mut summaries: Vec<WorkSummary> = Vec::with_capacity(evidence.len());
    let mut observations: Vec<Observation> = Vec::new();
    let mut observation_windows = Vec::with_capacity(evidence.len());
    let mut observations_truncated = false;
    let mut any_truncated = sessions_truncated || !source_failures.is_empty();
    for evidence in evidence {
        let page = evidence.observations;
        let row = evidence.row;
        let owner = InboxOwnerKey::new(&row.harness_id, &row.session_id, None);
        let loaded = page.observations.len();
        let next = page
            .older_position()
            .map(|before| DecisionObservationCursor {
                owner: owner.clone(),
                snapshot_id: page.snapshot_id,
                before,
            });
        observation_windows.push(DecisionObservationWindow {
            owner,
            loaded,
            limit: DECISION_OBSERVATION_PAGE_LIMIT,
            has_more: page.has_more,
            next,
        });
        observations_truncated |= page.has_more;
        any_truncated |= page.has_more;
        let truncated_for_summary = page.has_more || sessions_truncated;
        let summary = {
            let refs: Vec<&Observation> = page.observations.iter().collect();
            project_session_summary(&row, &refs, None, truncated_for_summary)
        };
        summaries.push(summary);
        observations.extend(page.observations);
    }
    let snapshot = Snapshot {
        observations,
        observations_truncated: any_truncated,
        history_snapshot_id: snapshot_id,
        ..Snapshot::default()
    };
    let diagnostics = CaptureDiagnostics {
        collection_truncated: sessions_truncated,
        ..CaptureDiagnostics::default()
    };
    let quality = project_capture_quality(&snapshot, &diagnostics);
    let mut captures: Vec<CaptureCoverage> = quality.sources.clone();
    captures.extend(quality.runs.iter().cloned());
    let page_truncated = any_truncated || next_sessions.is_some();
    let reduction = reduce_exception_candidates(&summaries, &captures, page_truncated);

    let mut labels = InboxCatalog::default();
    for row in sessions {
        let runtime = row.provider_label().to_owned();
        labels.insert_source(row.harness_id.clone(), runtime.clone());
        labels.insert_owner(
            row.harness_id.clone(),
            row.session_id.clone(),
            row.worker_id.as_deref(),
            InboxOwner {
                task: row
                    .task_title
                    .as_deref()
                    .map(agenturm_ui::human_task_title)
                    .map(str::to_owned),
                project: project_label(row),
                runtime,
                worker_name: None,
            },
        );
    }
    let routes = InboxRouteLookup::default();
    let mut state =
        InboxState::from_reduction(&reduction, &labels, &routes, InboxAvailability::Ready);
    state.set_filter(filter);
    DecisionPage {
        state,
        snapshot_id,
        history_identity,
        sessions_loaded: sessions.len(),
        sessions_limit: DECISION_SESSION_PAGE_LIMIT,
        sessions_truncated,
        next_sessions,
        observation_windows,
        observations_truncated,
        source_failures,
    }
}

fn project_label(row: &RecordedSession) -> Option<String> {
    let _origin = row.project_origin?;
    let project = row.project_path.as_deref()?.trim();
    let name = std::path::Path::new(project).file_name()?.to_string_lossy();
    (!name.is_empty()).then(|| name.into_owned())
}

fn page_read_failure(
    error: &str,
    source_id: Option<String>,
    expected: Option<ReadSnapshot>,
) -> DecisionFailure {
    if is_snapshot_error(error) {
        DecisionFailure::snapshot_drift(expected, None, source_id, None)
    } else {
        DecisionFailure::source_read(source_id, None)
    }
}

fn is_snapshot_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("snapshot") || lower.contains("history changed")
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::exception_candidates::ExceptionKind;
    use agenturm_kernel::{ExtensionId, ObservationIdentity, ObservationKind, ObservationStore};
    use agenturm_store::Store;
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;
    use std::time::{Duration, SystemTime};

    struct Scratch {
        dir: PathBuf,
        path: PathBuf,
    }

    impl Scratch {
        fn new(name: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "agenturm-decision-loader-{name}-{}-{}-{:?}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed),
                SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("history.sqlite");
            Self { dir, path }
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn running_observation(
        source: &ExtensionId,
        session: &str,
        event: &str,
        timestamp: u64,
    ) -> Observation {
        let mut observation = Observation {
            harness_id: source.clone(),
            event_id: event.into(),
            revision: 0,
            identity: ObservationIdentity::session(session),
            observed_at_unix_ns: timestamp,
            kind: ObservationKind::Lifecycle {
                state: "running".into(),
                reason_code: None,
            },
        };
        observation.identity.turn_id = Some(format!("{session}-turn"));
        observation
    }

    fn activity_observation(
        source: &ExtensionId,
        session: &str,
        event: &str,
        timestamp: u64,
    ) -> Observation {
        Observation {
            harness_id: source.clone(),
            event_id: event.into(),
            revision: 0,
            identity: ObservationIdentity::session(session),
            observed_at_unix_ns: timestamp,
            kind: ObservationKind::Activity {
                category: "synthetic".into(),
            },
        }
    }

    fn request(
        generation: u64,
        source: DecisionSourceScope,
        filter: InboxFilter,
        owner: Option<InboxOwnerKey>,
        page: DecisionPageRequest,
    ) -> DecisionRequest {
        DecisionRequest {
            key: DecisionRequestKey {
                generation,
                source,
                filter,
                owner,
            },
            page,
        }
    }

    fn empty_page(snapshot_id: ReadSnapshot) -> DecisionPage {
        let reduction = reduce_exception_candidates(&[], &[], false);
        let labels = InboxCatalog::default();
        let routes = InboxRouteLookup::default();
        let mut state =
            InboxState::from_reduction(&reduction, &labels, &routes, InboxAvailability::Ready);
        state.set_filter(InboxFilter::All);
        DecisionPage {
            state,
            snapshot_id,
            history_identity: None,
            sessions_loaded: 0,
            sessions_limit: DECISION_SESSION_PAGE_LIMIT,
            sessions_truncated: false,
            next_sessions: None,
            observation_windows: Vec::new(),
            observations_truncated: false,
            source_failures: Vec::new(),
        }
    }

    fn wait_response(loader: &DecisionLoader) -> DecisionResponse {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(response) = loader.try_response() {
                return response;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for decision loader response"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn candidate_session_ids(page: &DecisionPage) -> Vec<String> {
        page.state
            .queue()
            .items()
            .filter_map(|item| item.scope.session_id.clone())
            .collect()
    }

    #[test]
    fn late_responses_never_replace_newer_owner_filter_or_source() {
        let mut state = DecisionHomeState::new();
        let first = state.begin(DecisionPageRequest::Newest);
        assert_eq!(first.key.generation, 1);
        state
            .accept(DecisionResponse {
                request: first.clone(),
                outcome: DecisionOutcome::Ready(empty_page(ReadSnapshot::from(10))),
            })
            .unwrap();
        assert_eq!(state.page().unwrap().snapshot_id, ReadSnapshot::from(10));

        let owner_a = InboxOwnerKey::new("harness.synthetic-a", "session-a", None);
        let owner_b = InboxOwnerKey::new("harness.synthetic-b", "session-b", None);
        state.select_owner(Some(owner_a.clone()));
        let generation_after_owner = state.key().generation;
        let wrong_owner = DecisionResponse {
            request: request(
                generation_after_owner,
                DecisionSourceScope::All,
                InboxFilter::All,
                Some(owner_b.clone()),
                DecisionPageRequest::Newest,
            ),
            outcome: DecisionOutcome::Ready(empty_page(ReadSnapshot::from(98))),
        };
        assert_eq!(
            state.accept(wrong_owner),
            Err(DecisionStaleRejection::DifferentOwner)
        );
        assert_eq!(state.page().unwrap().snapshot_id, ReadSnapshot::from(10));

        state.set_filter(InboxFilter::Working);
        let generation_after_filter = state.key().generation;
        let wrong_filter = DecisionResponse {
            request: request(
                generation_after_filter,
                DecisionSourceScope::All,
                InboxFilter::All,
                Some(owner_a.clone()),
                DecisionPageRequest::Newest,
            ),
            outcome: DecisionOutcome::Ready(empty_page(ReadSnapshot::from(97))),
        };
        assert_eq!(
            state.accept(wrong_filter),
            Err(DecisionStaleRejection::ChangedFilter)
        );
        assert_eq!(state.page().unwrap().snapshot_id, ReadSnapshot::from(10));

        let late_first = DecisionResponse {
            request: first,
            outcome: DecisionOutcome::Ready(empty_page(ReadSnapshot::from(96))),
        };
        assert_eq!(
            state.accept(late_first),
            Err(DecisionStaleRejection::ChangedGeneration)
        );
        assert_eq!(state.page().unwrap().snapshot_id, ReadSnapshot::from(10));

        state.select_source(DecisionSourceScope::One("harness.synthetic-c".into()));
        assert!(state.page().is_none(), "changing source clears old rows");
        let generation_after_source = state.key().generation;
        let wrong_source = DecisionResponse {
            request: request(
                generation_after_source,
                DecisionSourceScope::All,
                InboxFilter::Working,
                Some(owner_a.clone()),
                DecisionPageRequest::Newest,
            ),
            outcome: DecisionOutcome::Ready(empty_page(ReadSnapshot::from(95))),
        };
        assert_eq!(
            state.accept(wrong_source),
            Err(DecisionStaleRejection::DifferentSource)
        );
        assert!(state.page().is_none());

        let next = state.begin(DecisionPageRequest::Newest);
        state
            .accept(DecisionResponse {
                request: next.clone(),
                outcome: DecisionOutcome::Ready(empty_page(ReadSnapshot::from(30))),
            })
            .unwrap();
        assert_eq!(state.page().unwrap().snapshot_id, ReadSnapshot::from(30));
        let stale_owner_same_generation = DecisionResponse {
            request: request(
                next.key.generation,
                DecisionSourceScope::One("harness.synthetic-c".into()),
                InboxFilter::Working,
                Some(owner_b),
                DecisionPageRequest::Newest,
            ),
            outcome: DecisionOutcome::Ready(empty_page(ReadSnapshot::from(94))),
        };
        assert_eq!(
            state.accept(stale_owner_same_generation),
            Err(DecisionStaleRejection::DifferentOwner)
        );
        assert_eq!(state.page().unwrap().snapshot_id, ReadSnapshot::from(30));
    }

    #[test]
    fn snapshot_drift_is_rejected_instead_of_mixed_into_the_page() {
        let mut state = DecisionHomeState::new();
        let first = state.begin(DecisionPageRequest::Newest);
        state
            .accept(DecisionResponse {
                request: first,
                outcome: DecisionOutcome::Ready(empty_page(ReadSnapshot::from(20))),
            })
            .unwrap();
        let cursor = DecisionSessionCursor {
            source: DecisionSourceScope::All,
            position: SessionPosition {
                observed_at_unix_ns: 1,
                harness_id: "harness.synthetic".into(),
                session_id: "session-1".into(),
                snapshot_id: ReadSnapshot::from(20),
            },
            history_identity: None,
        };
        let continuation = state.begin(DecisionPageRequest::AfterSessions(cursor.clone()));
        let drifted = DecisionResponse {
            request: continuation,
            outcome: DecisionOutcome::Ready(empty_page(ReadSnapshot::from(21))),
        };
        assert_eq!(
            state.accept(drifted),
            Err(DecisionStaleRejection::SnapshotDrift)
        );
        assert_eq!(state.page().unwrap().snapshot_id, ReadSnapshot::from(20));

        let store_dir = Scratch::new("drift-worker");
        let db = store_dir.path.clone();
        {
            let mut store = Store::open(&db).unwrap();
            let source = ExtensionId::parse("harness.synthetic-drift").unwrap();
            store
                .commit(
                    source.as_str(),
                    None,
                    "loaded",
                    &[running_observation(&source, "session-1", "event-1", 10)],
                )
                .unwrap();
        }
        let store = Store::open_read_only(&db).unwrap();
        let mut broken = cursor;
        broken.position.snapshot_id = ReadSnapshot::new(999, None);
        let request = request(
            1,
            DecisionSourceScope::All,
            InboxFilter::All,
            None,
            DecisionPageRequest::AfterSessions(broken),
        );
        let outcome = load_decision_outcome(&store, &db, &request, &AtomicBool::new(false));
        match outcome {
            DecisionOutcome::Failed(failure) => {
                assert!(failure.is_snapshot_drift());
                assert!(matches!(
                    failure.kind,
                    DecisionFailureKind::SnapshotDrift {
                        expected: Some(_),
                        ..
                    }
                ));
            }
            other => panic!("expected snapshot drift failure, got {other:?}"),
        }
    }

    #[test]
    fn session_page_continuation_reaches_the_25th_session() {
        let scratch = Scratch::new("twenty-five");
        let db = scratch.path.clone();
        {
            let mut store = Store::open(&db).unwrap();
            let source = ExtensionId::parse("harness.synthetic-25").unwrap();
            let observations: Vec<_> = (1..=25)
                .map(|index| {
                    running_observation(
                        &source,
                        &format!("session-{index:02}"),
                        &format!("event-{index:02}"),
                        100 - index as u64,
                    )
                })
                .collect();
            store
                .commit(source.as_str(), None, "loaded", &observations)
                .unwrap();
        }
        let store = Store::open_read_only(&db).unwrap();
        let first_request = request(
            1,
            DecisionSourceScope::All,
            InboxFilter::All,
            None,
            DecisionPageRequest::Newest,
        );
        let DecisionOutcome::Ready(first) =
            load_decision_outcome(&store, &db, &first_request, &AtomicBool::new(false))
        else {
            panic!("expected first page");
        };
        assert_eq!(first.sessions_loaded, 24);
        assert_eq!(first.sessions_limit, 24);
        assert_eq!(first.sessions_limit, DECISION_SESSION_PAGE_LIMIT);
        assert!(first.sessions_truncated);
        assert!(first.has_more_sessions());
        let cursor = first
            .next_sessions
            .clone()
            .expect("the 25th session is reachable through a cursor");
        assert_eq!(cursor.snapshot_id(), first.snapshot_id);
        let first_sessions = candidate_session_ids(&first);
        assert!(first_sessions.iter().any(|id| id == "session-24"));
        assert!(!first_sessions.iter().any(|id| id == "session-25"));

        let second_request = request(
            2,
            DecisionSourceScope::All,
            InboxFilter::All,
            None,
            DecisionPageRequest::AfterSessions(cursor),
        );
        let DecisionOutcome::Ready(second) =
            load_decision_outcome(&store, &db, &second_request, &AtomicBool::new(false))
        else {
            panic!("expected continuation page");
        };
        assert_eq!(second.snapshot_id, first.snapshot_id);
        assert_eq!(second.sessions_loaded, 1);
        assert!(!second.sessions_truncated);
        assert!(!second.has_more_sessions());
        assert!(
            candidate_session_ids(&second)
                .iter()
                .any(|id| id == "session-25"),
            "the 25th session must appear through continuation"
        );
    }

    #[test]
    fn observation_limit_discloses_the_501st_event() {
        let scratch = Scratch::new("five-hundred-one");
        let db = scratch.path.clone();
        {
            let mut store = Store::open(&db).unwrap();
            let source = ExtensionId::parse("harness.synthetic-501").unwrap();
            let mut observations: Vec<_> = (1..=500)
                .map(|index| {
                    activity_observation(
                        &source,
                        "session-501",
                        &format!("activity-{index:03}"),
                        index,
                    )
                })
                .collect();
            observations.push(running_observation(&source, "session-501", "running", 501));
            store
                .commit(source.as_str(), None, "loaded", &observations)
                .unwrap();
        }
        let store = Store::open_read_only(&db).unwrap();
        let request = request(
            1,
            DecisionSourceScope::All,
            InboxFilter::All,
            None,
            DecisionPageRequest::Newest,
        );
        let DecisionOutcome::Ready(page) =
            load_decision_outcome(&store, &db, &request, &AtomicBool::new(false))
        else {
            panic!("expected bounded observation page");
        };
        let owner = InboxOwnerKey::new("harness.synthetic-501", "session-501", None);
        let window = page
            .observation_window(&owner)
            .expect("session observation window is explicit");
        assert_eq!(window.limit, 500);
        assert_eq!(window.limit, DECISION_OBSERVATION_PAGE_LIMIT);
        assert_eq!(window.loaded, 500);
        assert!(window.has_more, "the 501st event must be disclosed");
        let next = window.next.as_ref().expect("older event cursor");
        assert_eq!(next.owner, owner);
        assert_eq!(next.snapshot_id, page.snapshot_id);
        assert_eq!(next.before.observed_at_unix_ns, 2);
        assert!(page.observations_truncated);
        assert!(page.has_more_observations());
        assert!(page.is_partial());
        assert!(
            page.state.queue().coverage().is_partial(),
            "bounded observation page must stay visibly partial"
        );
        assert!(page.state.queue().items().any(|item| {
            item.scope.session_id.as_deref() == Some("session-501")
                && item.kind == ExceptionKind::AgentRunning
        }));
    }

    #[test]
    fn per_source_failure_is_isolated_and_disclosed() {
        let scratch = Scratch::new("source-failure");
        let db = scratch.path.clone();
        let source_a = ExtensionId::parse("harness.synthetic-a").unwrap();
        let source_b = ExtensionId::parse("harness.synthetic-b").unwrap();
        {
            let mut store = Store::open(&db).unwrap();
            let observations_b = vec![
                running_observation(&source_b, "session-b1", "b1", 30),
                running_observation(&source_b, "session-b2", "b2", 29),
            ];
            store
                .commit(source_b.as_str(), None, "loaded-b", &observations_b)
                .unwrap();
            store
                .commit(
                    source_a.as_str(),
                    None,
                    "loaded-a",
                    &[running_observation(&source_a, "session-a", "a1", 20)],
                )
                .unwrap();
        }
        let store = Store::open_read_only(&db).unwrap();
        let page = store
            .query_roster_sessions(&SessionQuery::latest(DECISION_SESSION_PAGE_LIMIT))
            .unwrap();
        let snapshot_id = page.snapshot_id;
        let mut catalog = basic_session_catalog(&store, &page);
        let mut page = page;
        enrich_session_catalog(&store, &db, &mut page, &mut catalog, false, None);
        let sessions: Vec<_> = catalog
            .sessions
            .iter()
            .take(DECISION_SESSION_PAGE_LIMIT)
            .cloned()
            .collect();
        let calls = Arc::new(Mutex::new(BTreeMap::<String, usize>::new()));
        let calls_for_read = &calls;
        let source_b_id = source_b.as_str();
        let store_ref = &store;
        let (evidence, failures) = collect_session_observations(
            &sessions,
            snapshot_id,
            &AtomicBool::new(false),
            move |row, snapshot| {
                *calls_for_read
                    .lock()
                    .unwrap()
                    .entry(row.harness_id.clone())
                    .or_default() += 1;
                if row.harness_id == source_b_id {
                    Err("injected source failure with private details".into())
                } else {
                    read_session_observations(store_ref, row, snapshot)
                }
            },
        )
        .unwrap();
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].source_id.as_deref(), Some(source_b.as_str()));
        assert_eq!(failures[0].kind, DecisionFailureKind::SourceReadFailed);
        assert_eq!(
            failures[0].message,
            "Saved history source could not be read."
        );
        assert!(!failures[0].message.contains("private details"));
        assert!(
            evidence
                .iter()
                .all(|row| row.row.harness_id == source_a.as_str())
        );
        let calls = calls.lock().unwrap();
        assert_eq!(calls.get(source_b.as_str()).copied(), Some(1));
        assert_eq!(calls.get(source_a.as_str()).copied(), Some(1));

        let page = assemble_decision_page(
            &sessions,
            evidence,
            failures,
            snapshot_id,
            store.workspace_history_identity(),
            None,
            false,
            InboxFilter::All,
        );
        assert_eq!(page.source_failures.len(), 1);
        assert!(page.is_partial());
        assert!(page.state.queue().coverage().is_partial());
        let items: Vec<_> = page.state.queue().items().collect();
        assert!(
            items
                .iter()
                .any(|item| item.scope.source_id.as_str() == source_a.as_str())
        );
        assert!(
            !items
                .iter()
                .any(|item| item.scope.source_id.as_str() == source_b.as_str()),
            "a failed source must not be presented as an empty/clean queue"
        );
    }

    #[test]
    fn bounded_queue_coalesces_refreshes_to_the_latest_intent() {
        let (started_tx, started_rx) = mpsc::channel::<u64>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let mut loader = DecisionLoader::spawn_with(move |request, _cancel| {
            let generation = request.key.generation;
            let _ = started_tx.send(generation);
            let _ = release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5));
            Some(DecisionOutcome::Ready(empty_page(ReadSnapshot::from(
                generation,
            ))))
        })
        .unwrap();

        loader.submit(request(
            1,
            DecisionSourceScope::All,
            InboxFilter::All,
            None,
            DecisionPageRequest::Newest,
        ));
        assert_eq!(started_rx.recv_timeout(Duration::from_secs(5)).unwrap(), 1);
        for generation in 2..=10 {
            loader.submit(request(
                generation,
                DecisionSourceScope::All,
                InboxFilter::All,
                None,
                DecisionPageRequest::Newest,
            ));
            assert_eq!(
                loader.queued_request_count(),
                1,
                "mailbox keeps at most one coalesced replacement"
            );
        }
        // Release the in-flight stale job. It is canceled and must not be
        // delivered; the worker must pick only the newest coalesced job.
        release_tx.send(()).unwrap();
        assert_eq!(started_rx.recv_timeout(Duration::from_secs(5)).unwrap(), 10);
        assert!(loader.try_response().is_none());
        release_tx.send(()).unwrap();
        let response = wait_response(&loader);
        assert_eq!(response.request.key.generation, 10);
        assert_eq!(response.page().unwrap().snapshot_id, ReadSnapshot::from(10));
        assert_eq!(loader.queued_request_count(), 0);
        assert!(!loader.result_pending());
        assert!(
            started_rx.try_recv().is_err(),
            "intermediate coalesced requests never start"
        );
    }

    #[test]
    fn stale_in_flight_work_observes_cancellation() {
        let (started_tx, started_rx) = mpsc::channel::<u64>();
        let cancelled_observed = Arc::new(AtomicBool::new(false));
        let cancelled_flag = Arc::clone(&cancelled_observed);
        let mut loader = DecisionLoader::spawn_with(move |request, cancel| {
            let generation = request.key.generation;
            let _ = started_tx.send(generation);
            if generation == 1 {
                let deadline = Instant::now() + Duration::from_secs(5);
                while !cancel.load(Ordering::Acquire) {
                    assert!(Instant::now() < deadline, "cancellation was not observed");
                    std::thread::sleep(Duration::from_millis(1));
                }
                cancelled_flag.store(true, Ordering::Release);
                Some(DecisionOutcome::Ready(empty_page(ReadSnapshot::from(1))))
            } else {
                Some(DecisionOutcome::Ready(empty_page(ReadSnapshot::from(
                    generation,
                ))))
            }
        })
        .unwrap();

        loader.submit(request(
            1,
            DecisionSourceScope::All,
            InboxFilter::All,
            None,
            DecisionPageRequest::Newest,
        ));
        assert_eq!(started_rx.recv_timeout(Duration::from_secs(5)).unwrap(), 1);
        loader.submit(request(
            2,
            DecisionSourceScope::One("harness.synthetic".into()),
            InboxFilter::Working,
            Some(InboxOwnerKey::new(
                "harness.synthetic",
                "session-2",
                Some("worker-2"),
            )),
            DecisionPageRequest::Newest,
        ));
        assert_eq!(started_rx.recv_timeout(Duration::from_secs(5)).unwrap(), 2);
        let response = wait_response(&loader);
        assert_eq!(response.request.key.generation, 2);
        assert_eq!(response.page().unwrap().snapshot_id, ReadSnapshot::from(2));
        assert!(
            cancelled_observed.load(Ordering::Acquire),
            "the superseded read token must be canceled"
        );
    }

    #[test]
    fn polling_is_off_thread_and_never_reads_history() {
        let caller = std::thread::current().id();
        let (started_tx, started_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let worker_thread = Arc::new(Mutex::new(None));
        let runs = Arc::new(AtomicUsize::new(0));
        let worker_thread_for_load = Arc::clone(&worker_thread);
        let runs_for_load = Arc::clone(&runs);
        let mut loader = DecisionLoader::spawn_with(move |_request, _cancel| {
            *worker_thread_for_load.lock().unwrap() = Some(std::thread::current().id());
            runs_for_load.fetch_add(1, Ordering::Relaxed);
            let _ = started_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
            Some(DecisionOutcome::Ready(empty_page(ReadSnapshot::from(1))))
        })
        .unwrap();
        loader.submit(request(
            1,
            DecisionSourceScope::All,
            InboxFilter::All,
            None,
            DecisionPageRequest::Newest,
        ));
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        // Simulate repeated frame polls while IO is in flight.
        for _ in 0..100 {
            assert!(loader.try_response().is_none());
        }
        assert_eq!(
            runs.load(Ordering::Relaxed),
            1,
            "frame polling must not invoke history IO or database reads"
        );
        release_tx.send(()).unwrap();
        let response = wait_response(&loader);
        assert_eq!(response.request.key.generation, 1);
        assert_eq!(runs.load(Ordering::Relaxed), 1);
        assert_ne!(
            *worker_thread.lock().unwrap(),
            Some(caller),
            "history IO must run on the loader worker thread"
        );
    }
}
