//! Progressive, generation-fenced reads for the opt-in decision Home surface.
//!
//! All database work happens inside [`load_decision_progressively`], which
//! callers invoke only on the existing off-thread foreground reader lane. It
//! reuses the bounded indexed summary page
//! ([`load_decision_summary_page`]) for first useful paint, publishes that
//! summary through the caller-supplied callback, then loads the complete
//! evidence page ([`load_decision_page`]) and returns it. Nothing in this
//! module spawns a second worker or touches a store from polling or UI code.
//!
//! The generation/source/filter/owner/snapshot fence ([`DecisionHomeState`])
//! rejects late summary or full responses instead of mixing them into newer
//! Home state. The shared request, failure, cursor and observation-window types
//! stay compatible with `decision_page`.

#![allow(dead_code)] // Wired into the workspace by the integration owner.
#![allow(clippy::result_large_err)] // Bounded DecisionFailure is part of the loader contract.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use agenturm_kernel::{ObservationPosition, ReadSnapshot};
use agenturm_store::SessionPosition;
use agenturm_ui::evidence_inbox::{InboxFilter, InboxOwnerKey};

use crate::HistoryReader;
use crate::decision_page::{
    DecisionPageModel, DecisionPageOptions, load_decision_page, load_decision_summary_page,
};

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
    pub(crate) fn cancelled(source_id: Option<String>) -> Self {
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

/// One fenced Home completion: either a pending summary page or the complete
/// evidence page, or a safe failure.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DecisionResponse {
    pub request: DecisionRequest,
    pub outcome: Result<DecisionPageModel, DecisionFailure>,
}

impl DecisionResponse {
    pub(crate) fn key(&self) -> &DecisionRequestKey {
        &self.request.key
    }

    pub(crate) fn page(&self) -> Option<&DecisionPageModel> {
        self.outcome.as_ref().ok()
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
/// state. Both the pending summary and the complete full page for the same
/// request are accepted in order; a stale generation or mismatched request key
/// is rejected.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct DecisionHomeState {
    key: DecisionRequestKey,
    page: Option<DecisionPageModel>,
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

    pub(crate) fn page(&self) -> Option<&DecisionPageModel> {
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
        if let Ok(page) = &response.outcome {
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
            Ok(page) => {
                self.page = Some(page);
                self.failure = None;
            }
            Err(failure) => {
                self.failure = Some(failure);
            }
        }
        self.loading = false;
        self.last_rejection = None;
        Ok(())
    }
}

/// Load a decision Home page progressively on the off-thread foreground reader
/// lane.
///
/// The first bounded indexed summary page is published through `publish` only
/// when the read has not been cancelled and the callback accepts it (returns
/// `true`); a rejected callback aborts without starting the full read. The
/// complete evidence page is then loaded and returned. Cancellation is checked
/// before the summary, before and after publishing it, and before and after the
/// full read, so no stale or late response is published after cancellation and
/// neither a summary failure nor a full-page failure is reported as success.
/// All store reads and the `publish` call run on the caller's worker lane; this
/// function never performs I/O on the UI thread and never spawns a thread.
pub(crate) fn load_decision_progressively(
    store: &impl HistoryReader,
    db: &Path,
    options: &DecisionPageOptions,
    cancel: &AtomicBool,
    publish: &mut dyn FnMut(DecisionPageModel) -> bool,
) -> Result<DecisionPageModel, DecisionFailure> {
    let source_id = options.source.harness_id().map(str::to_owned);
    if cancel.load(Ordering::Acquire) {
        return Err(DecisionFailure::cancelled(None));
    }
    let summary = load_decision_summary_page(store, db, options, cancel)?;
    if cancel.load(Ordering::Acquire) {
        return Err(DecisionFailure::cancelled(source_id));
    }
    if !publish(summary) {
        return Err(DecisionFailure::cancelled(source_id));
    }
    if cancel.load(Ordering::Acquire) {
        return Err(DecisionFailure::cancelled(source_id));
    }
    // Give the UI a brief bounded turn to paint the summary frame before the
    // heavier complete-evidence read allocates and touches history pages.
    // The delay is cancellation-bounded and does not affect first paint.
    for _ in 0..15 {
        if cancel.load(Ordering::Acquire) {
            return Err(DecisionFailure::cancelled(source_id));
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let full = load_decision_page(store, db, options, cancel)?;
    if cancel.load(Ordering::Acquire) {
        return Err(DecisionFailure::cancelled(source_id));
    }
    Ok(full)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decision_page::{DecisionPageMode, decision_reviews};
    use agenturm_kernel::{
        ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationPage,
        ObservationQuery, ObservationStore,
    };
    use agenturm_store::decision_summary::{
        DecisionSummaryPage, DecisionSummaryQuery, DecisionWindowPage, DecisionWindowQuery,
    };
    use agenturm_store::request_index_page::RequestQuery;
    use agenturm_store::{SessionPage, SessionQuery, Store};
    use agenturm_ui::RecordedSession;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicUsize;
    use std::time::SystemTime;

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

    fn lifecycle(
        source: &ExtensionId,
        session: &str,
        worker: Option<&str>,
        turn: &str,
        event: &str,
        state: &str,
        at: u64,
    ) -> Observation {
        let mut identity = ObservationIdentity::session(session);
        identity.worker_id = worker.map(str::to_owned);
        identity.turn_id = Some(turn.into());
        Observation {
            harness_id: source.clone(),
            event_id: event.into(),
            revision: 0,
            identity,
            observed_at_unix_ns: at,
            kind: ObservationKind::Lifecycle {
                state: state.into(),
                reason_code: None,
            },
        }
    }

    fn check_observation(
        source: &ExtensionId,
        session: &str,
        worker: Option<&str>,
        turn: &str,
        event: &str,
        result: &str,
        at: u64,
    ) -> Observation {
        let mut identity = ObservationIdentity::session(session);
        identity.worker_id = worker.map(str::to_owned);
        identity.turn_id = Some(turn.into());
        Observation {
            harness_id: source.clone(),
            event_id: event.into(),
            revision: 0,
            identity,
            observed_at_unix_ns: at,
            kind: ObservationKind::Check {
                category: "test".into(),
                result: result.into(),
            },
        }
    }

    fn commit(path: &std::path::Path, source: &ExtensionId, rows: &[Observation]) {
        static NEXT_COMMIT: AtomicUsize = AtomicUsize::new(0);
        let mut store = Store::open(path).unwrap();
        let expected = ObservationStore::source_cursor(&store, source.as_str()).unwrap();
        let next = format!("loaded-{}", NEXT_COMMIT.fetch_add(1, Ordering::Relaxed) + 1);
        store
            .commit(source.as_str(), expected.as_deref(), &next, rows)
            .unwrap();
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

    /// Test reader that delegates to a real read-only store while allowing
    /// focused failure/cancellation/call-count injection at the loader boundary.
    struct TestReader<'a> {
        inner: &'a Store,
        fail_roster: bool,
        fail_window: bool,
        cancel_on_summary: Option<&'a AtomicBool>,
        roster_calls: AtomicUsize,
        window_calls: AtomicUsize,
    }

    impl<'a> TestReader<'a> {
        fn new(inner: &'a Store) -> Self {
            Self {
                inner,
                fail_roster: false,
                fail_window: false,
                cancel_on_summary: None,
                roster_calls: AtomicUsize::new(0),
                window_calls: AtomicUsize::new(0),
            }
        }

        fn roster_calls(&self) -> usize {
            self.roster_calls.load(Ordering::Relaxed)
        }

        fn window_calls(&self) -> usize {
            self.window_calls.load(Ordering::Relaxed)
        }
    }

    impl ObservationStore for TestReader<'_> {
        fn source_cursor(&self, source_id: &str) -> Result<Option<String>, String> {
            ObservationStore::source_cursor(self.inner, source_id)
        }

        fn load_observations(&self, limit: usize) -> Result<ObservationPage, String> {
            ObservationStore::load_observations(self.inner, limit)
        }

        fn commit(
            &mut self,
            _source_id: &str,
            _expected_cursor: Option<&str>,
            _next_cursor: &str,
            _rows: &[Observation],
        ) -> Result<agenturm_kernel::StoreCommit, String> {
            Err("test reader is read-only".into())
        }

        fn query_observations(&self, query: &ObservationQuery) -> Result<ObservationPage, String> {
            ObservationStore::query_observations(self.inner, query)
        }
    }

    impl HistoryReader for TestReader<'_> {
        fn query_review_history(
            &self,
            query: &ObservationQuery,
            turn: Option<&str>,
            worker: Option<Option<&str>>,
        ) -> Result<Option<ObservationPage>, String> {
            HistoryReader::query_review_history(self.inner, query, turn, worker)
        }

        fn query_pending_requests(
            &self,
            query: &RequestQuery,
        ) -> Result<Option<agenturm_store::request_index_page::RequestPage>, String> {
            HistoryReader::query_pending_requests(self.inner, query)
        }

        fn query_decision_summary(
            &self,
            query: &DecisionSummaryQuery,
        ) -> Result<Option<DecisionSummaryPage>, String> {
            if let Some(cancel) = self.cancel_on_summary {
                cancel.store(true, Ordering::Release);
            }
            HistoryReader::query_decision_summary(self.inner, query)
        }

        fn query_decision_observation_window(
            &self,
            query: &DecisionWindowQuery,
        ) -> Result<Option<DecisionWindowPage>, String> {
            self.window_calls.fetch_add(1, Ordering::Relaxed);
            if self.fail_window {
                return Err("injected snapshot change while loading evidence".into());
            }
            HistoryReader::query_decision_observation_window(self.inner, query)
        }

        fn review_ledger(
            &self,
            path: &std::path::Path,
            session: &RecordedSession,
        ) -> Result<crate::ReviewLedger, String> {
            HistoryReader::review_ledger(self.inner, path, session)
        }

        fn query_selected_evals(
            &self,
            source: &ExtensionId,
            query: &agenturm_store::SelectedEvalQuery,
        ) -> Result<Option<agenturm_store::SelectedEvalPage>, String> {
            HistoryReader::query_selected_evals(self.inner, source, query)
        }

        fn workspace_history_identity(&self) -> Option<String> {
            HistoryReader::workspace_history_identity(self.inner)
        }

        fn session_title_store(&self) -> Option<&Store> {
            HistoryReader::session_title_store(self.inner)
        }

        fn workspace_ledger(
            &self,
            marker: &std::path::Path,
        ) -> Result<agenturm_store::WorkspaceLedger, String> {
            HistoryReader::workspace_ledger(self.inner, marker)
        }

        fn query_execution_clocks(
            &self,
            query: &agenturm_store::native_attention::ExecutionClockQuery,
        ) -> Result<agenturm_store::native_attention::ExecutionClockPage, String> {
            HistoryReader::query_execution_clocks(self.inner, query)
        }

        fn query_native_attention(
            &self,
            query: &agenturm_store::native_attention::NativeAttentionQuery,
        ) -> Result<agenturm_store::native_attention::NativeAttentionPage, String> {
            HistoryReader::query_native_attention(self.inner, query)
        }

        fn query_standalone_trace(
            &self,
            query: &agenturm_store::StandaloneTraceQuery,
        ) -> Result<ObservationPage, String> {
            HistoryReader::query_standalone_trace(self.inner, query)
        }

        fn query_projected_history(
            &self,
            query: &ObservationQuery,
            projection: &agenturm_kernel::retained_history::HistoryProjection,
            turn: Option<&str>,
            worker: Option<Option<&str>>,
        ) -> Result<ObservationPage, String> {
            HistoryReader::query_projected_history(self.inner, query, projection, turn, worker)
        }

        fn query_mcp_traces(
            &self,
            query: &agenturm_store::McpTraceQuery,
        ) -> Result<Option<ObservationPage>, String> {
            HistoryReader::query_mcp_traces(self.inner, query)
        }

        fn query_metric_history(
            &self,
            query: &agenturm_kernel::retained_history::MetricHistoryQuery,
        ) -> Result<agenturm_kernel::retained_history::MetricHistoryPage, String> {
            HistoryReader::query_metric_history(self.inner, query)
        }

        fn query_usage_history(
            &self,
            query: &agenturm_kernel::retained_history::UsageHistoryQuery,
        ) -> Result<agenturm_kernel::retained_history::UsageHistoryPage, String> {
            HistoryReader::query_usage_history(self.inner, query)
        }

        fn query_sessions(&self, query: &SessionQuery) -> Result<SessionPage, String> {
            HistoryReader::query_roster_sessions(self.inner, query)
        }

        fn query_roster_sessions(&self, query: &SessionQuery) -> Result<SessionPage, String> {
            self.roster_calls.fetch_add(1, Ordering::Relaxed);
            if self.fail_roster {
                return Err("injected summary roster read failure".into());
            }
            HistoryReader::query_roster_sessions(self.inner, query)
        }

        fn query_linked_traces(&self, query: &ObservationQuery) -> Result<ObservationPage, String> {
            HistoryReader::query_linked_traces(self.inner, query)
        }

        fn query_linked_turn_traces(
            &self,
            query: &ObservationQuery,
            turn_id: &str,
            worker_id: Option<&str>,
        ) -> Result<ObservationPage, String> {
            HistoryReader::query_linked_turn_traces(self.inner, query, turn_id, worker_id)
        }

        fn review_trace_turn(
            &self,
            query: &crate::TraceReviewQuery,
        ) -> Result<Option<crate::ResolvedTraceReview>, String> {
            HistoryReader::review_trace_turn(self.inner, query)
        }
    }

    fn sample_page(scratch: &Scratch, source: &ExtensionId) -> DecisionPageModel {
        commit(
            &scratch.path,
            source,
            &[lifecycle(
                source,
                "session-fence",
                Some("worker-fence"),
                "turn-fence",
                "fence-start",
                "running",
                10,
            )],
        );
        let store = Store::open_read_only(&scratch.path).unwrap();
        load_decision_summary_page(
            &store,
            &scratch.path,
            &DecisionPageOptions::saved(),
            &AtomicBool::new(false),
        )
        .unwrap()
    }

    #[test]
    fn progressive_loader_publishes_summary_first_then_returns_complete_model() {
        let scratch = Scratch::new("progressive");
        let source = ExtensionId::parse("harness.synthetic-progressive").unwrap();
        let other = ExtensionId::parse("harness.synthetic-progressive-other").unwrap();
        commit(
            &scratch.path,
            &source,
            &[
                lifecycle(
                    &source,
                    "session-progressive",
                    Some("worker-progressive"),
                    "turn-progressive",
                    "start",
                    "running",
                    10,
                ),
                check_observation(
                    &source,
                    "session-progressive",
                    Some("worker-progressive"),
                    "turn-progressive",
                    "check",
                    "passed",
                    11,
                ),
            ],
        );
        commit(
            &scratch.path,
            &other,
            &[lifecycle(
                &other,
                "session-other",
                None,
                "turn-other",
                "other-start",
                "running",
                20,
            )],
        );
        let store = Store::open_read_only(&scratch.path).unwrap();
        let worker = InboxOwnerKey::new(
            source.as_str(),
            "session-progressive",
            Some("worker-progressive"),
        );
        let options = DecisionPageOptions::saved()
            .with_source(DecisionSourceScope::One(source.as_str().to_owned()))
            .with_filter(InboxFilter::Working)
            .with_selected_owner(Some(worker.clone()));
        let caller = std::thread::current().id();
        let mut published = Vec::new();
        let full = load_decision_progressively(
            &store,
            &scratch.path,
            &options,
            &AtomicBool::new(false),
            &mut |page| {
                assert_eq!(std::thread::current().id(), caller);
                published.push(page);
                true
            },
        )
        .unwrap();
        assert_eq!(
            published.len(),
            1,
            "summary is published exactly once before the full page returns"
        );
        let summary = &published[0];
        assert_eq!(summary.mode(), DecisionPageMode::Saved);
        assert!(summary.evidence_pending);
        assert!(summary.observation_windows.is_empty());
        assert_eq!(summary.state.filter(), InboxFilter::Working);
        assert_eq!(summary.selected_owner(), Some(worker.clone()));
        assert!(!summary.selected_owner_missing);
        assert!(
            summary
                .source_coverage
                .iter()
                .all(|coverage| coverage.source_id == source.as_str())
        );
        assert!(summary.ranked.iter().any(|row| row.owner == worker));
        assert!(
            summary
                .verdicts
                .verdicts
                .iter()
                .all(|verdict| verdict.verification.checks.is_empty())
        );
        assert!(!summary.monitor_health.is_clear());
        assert!(
            decision_reviews(summary)
                .values()
                .all(|review| review.checks.is_empty())
        );

        assert!(!full.evidence_pending);
        assert_eq!(full.mode(), DecisionPageMode::Saved);
        assert_eq!(full.snapshot_id, summary.snapshot_id);
        assert_eq!(full.state.filter(), InboxFilter::Working);
        assert_eq!(full.selected_owner(), Some(worker.clone()));
        assert!(!full.selected_owner_missing);
        assert!(
            full.source_coverage
                .iter()
                .all(|coverage| coverage.source_id == source.as_str())
        );
        assert!(full.ranked.iter().any(|row| row.owner == worker));
        assert!(
            full.observation_window(&worker).is_some(),
            "full page exposes the owner observation window"
        );
        assert!(
            full.verdicts
                .verdicts
                .iter()
                .any(|verdict| !verdict.verification.checks.is_empty()),
            "full page loads recorded check evidence"
        );
    }

    #[test]
    fn progressive_loader_applies_continuation_to_summary_and_full_pages() {
        let scratch = Scratch::new("progressive-continuation");
        let source = ExtensionId::parse("harness.synthetic-progressive-25").unwrap();
        let rows: Vec<_> = (1..=25)
            .map(|index| {
                lifecycle(
                    &source,
                    &format!("session-{index:02}"),
                    None,
                    &format!("turn-{index:02}"),
                    &format!("event-{index:02}"),
                    "running",
                    100 - index as u64,
                )
            })
            .collect();
        commit(&scratch.path, &source, &rows);
        let store = Store::open_read_only(&scratch.path).unwrap();
        let options = DecisionPageOptions::saved();
        let first =
            load_decision_summary_page(&store, &scratch.path, &options, &AtomicBool::new(false))
                .unwrap();
        assert_eq!(first.sessions_loaded, 24);
        let cursor = first.next_sessions.clone().expect("25th session cursor");
        let continuation = options.with_page(DecisionPageRequest::AfterSessions(cursor));
        let mut published = Vec::new();
        let full = load_decision_progressively(
            &store,
            &scratch.path,
            &continuation,
            &AtomicBool::new(false),
            &mut |page| {
                published.push(page);
                true
            },
        )
        .unwrap();
        assert_eq!(published.len(), 1);
        let summary = &published[0];
        assert!(summary.evidence_pending);
        assert_eq!(summary.snapshot_id, first.snapshot_id);
        assert_eq!(summary.sessions_loaded, 1);
        assert!(!summary.has_more_sessions());
        assert!(
            summary
                .ranked
                .iter()
                .any(|row| row.owner.session_id == "session-25")
        );
        assert!(!full.evidence_pending);
        assert_eq!(full.snapshot_id, first.snapshot_id);
        assert_eq!(full.sessions_loaded, 1);
        assert!(!full.has_more_sessions());
        assert!(
            full.ranked
                .iter()
                .any(|row| row.owner.session_id == "session-25")
        );
        let owner = InboxOwnerKey::new(source.as_str(), "session-25", None);
        assert!(full.observation_window(&owner).is_some());
    }

    #[test]
    fn progressive_loader_never_publishes_when_cancelled_before_or_during_summary() {
        let scratch = Scratch::new("progressive-cancel-summary");
        let source = ExtensionId::parse("harness.synthetic-cancel-summary").unwrap();
        commit(
            &scratch.path,
            &source,
            &[lifecycle(
                &source,
                "session-cancel",
                None,
                "turn-cancel",
                "cancel-start",
                "running",
                10,
            )],
        );
        let store = Store::open_read_only(&scratch.path).unwrap();
        let options = DecisionPageOptions::saved();
        let mut publish_calls = 0;

        let reader = TestReader {
            fail_roster: true,
            ..TestReader::new(&store)
        };
        let failure = load_decision_progressively(
            &reader,
            &scratch.path,
            &options,
            &AtomicBool::new(true),
            &mut |_| {
                publish_calls += 1;
                true
            },
        )
        .unwrap_err();
        assert_eq!(failure.kind, DecisionFailureKind::Cancelled);
        assert_eq!(publish_calls, 0);
        assert_eq!(
            reader.roster_calls(),
            0,
            "cancelled read must not touch store"
        );
        assert_eq!(reader.window_calls(), 0);

        let cancel = AtomicBool::new(false);
        let reader = TestReader {
            cancel_on_summary: Some(&cancel),
            ..TestReader::new(&store)
        };
        let failure =
            load_decision_progressively(&reader, &scratch.path, &options, &cancel, &mut |_| {
                publish_calls += 1;
                true
            })
            .unwrap_err();
        assert_eq!(failure.kind, DecisionFailureKind::Cancelled);
        assert_eq!(publish_calls, 0);
        assert_eq!(reader.roster_calls(), 1);
        assert_eq!(reader.window_calls(), 0);
    }

    #[test]
    fn progressive_loader_stops_after_cancellation_during_publish() {
        let scratch = Scratch::new("progressive-cancel-publish");
        let source = ExtensionId::parse("harness.synthetic-cancel-publish").unwrap();
        commit(
            &scratch.path,
            &source,
            &[lifecycle(
                &source,
                "session-cancel-publish",
                None,
                "turn-cancel-publish",
                "start",
                "running",
                10,
            )],
        );
        let store = Store::open_read_only(&scratch.path).unwrap();
        let reader = TestReader::new(&store);
        let cancel = AtomicBool::new(false);
        let mut published = 0;
        let failure = load_decision_progressively(
            &reader,
            &scratch.path,
            &DecisionPageOptions::saved(),
            &cancel,
            &mut |page| {
                assert!(page.evidence_pending);
                published += 1;
                cancel.store(true, Ordering::Release);
                true
            },
        )
        .unwrap_err();
        assert_eq!(failure.kind, DecisionFailureKind::Cancelled);
        assert_eq!(published, 1);
        assert_eq!(
            reader.roster_calls(),
            1,
            "full page load must not start after cancellation"
        );
        assert_eq!(reader.window_calls(), 0);
    }

    #[test]
    fn progressive_loader_aborts_when_summary_publish_is_rejected() {
        let scratch = Scratch::new("progressive-reject-publish");
        let source = ExtensionId::parse("harness.synthetic-reject-publish").unwrap();
        commit(
            &scratch.path,
            &source,
            &[lifecycle(
                &source,
                "session-reject-publish",
                None,
                "turn-reject-publish",
                "start",
                "running",
                10,
            )],
        );
        let store = Store::open_read_only(&scratch.path).unwrap();
        let reader = TestReader::new(&store);
        let mut calls = 0;
        let failure = load_decision_progressively(
            &reader,
            &scratch.path,
            &DecisionPageOptions::saved(),
            &AtomicBool::new(false),
            &mut |page| {
                assert!(page.evidence_pending);
                calls += 1;
                false
            },
        )
        .unwrap_err();
        assert_eq!(failure.kind, DecisionFailureKind::Cancelled);
        assert_eq!(calls, 1);
        assert_eq!(reader.roster_calls(), 1);
        assert_eq!(reader.window_calls(), 0);
    }

    #[test]
    fn progressive_loader_reports_summary_failure_without_publishing() {
        let scratch = Scratch::new("progressive-summary-failure");
        let source = ExtensionId::parse("harness.synthetic-summary-failure").unwrap();
        commit(
            &scratch.path,
            &source,
            &[lifecycle(
                &source,
                "session-summary-failure",
                None,
                "turn-summary-failure",
                "start",
                "running",
                10,
            )],
        );
        let store = Store::open_read_only(&scratch.path).unwrap();
        let reader = TestReader {
            fail_roster: true,
            ..TestReader::new(&store)
        };
        let mut calls = 0;
        let failure = load_decision_progressively(
            &reader,
            &scratch.path,
            &DecisionPageOptions::saved(),
            &AtomicBool::new(false),
            &mut |_| {
                calls += 1;
                true
            },
        )
        .unwrap_err();
        assert_eq!(failure.kind, DecisionFailureKind::SourceReadFailed);
        assert_eq!(calls, 0);
        assert_eq!(reader.roster_calls(), 1);
        assert_eq!(reader.window_calls(), 0);
    }

    #[test]
    fn progressive_loader_reports_full_failure_after_summary_publish() {
        let scratch = Scratch::new("progressive-full-failure");
        let source = ExtensionId::parse("harness.synthetic-full-failure").unwrap();
        commit(
            &scratch.path,
            &source,
            &[lifecycle(
                &source,
                "session-full-failure",
                None,
                "turn-full-failure",
                "start",
                "running",
                10,
            )],
        );
        let store = Store::open_read_only(&scratch.path).unwrap();
        let reader = TestReader {
            fail_window: true,
            ..TestReader::new(&store)
        };
        let mut published = Vec::new();
        let failure = load_decision_progressively(
            &reader,
            &scratch.path,
            &DecisionPageOptions::saved(),
            &AtomicBool::new(false),
            &mut |page| {
                published.push(page);
                true
            },
        )
        .unwrap_err();
        assert_eq!(published.len(), 1);
        assert!(published[0].evidence_pending);
        assert!(failure.is_snapshot_drift());
        assert!(matches!(
            failure.kind,
            DecisionFailureKind::SnapshotDrift {
                expected: Some(_),
                ..
            }
        ));
        assert_eq!(reader.roster_calls(), 2);
        assert_eq!(reader.window_calls(), 1);
    }

    #[test]
    fn late_responses_never_replace_newer_owner_filter_or_source() {
        let scratch = Scratch::new("fence-late");
        let source = ExtensionId::parse("harness.synthetic-fence-late").unwrap();
        let base = sample_page(&scratch, &source);
        let with_snapshot = |snapshot: ReadSnapshot| {
            let mut page = base.clone();
            page.snapshot_id = snapshot;
            page
        };
        let mut state = DecisionHomeState::new();
        let first = state.begin(DecisionPageRequest::Newest);
        assert_eq!(first.key.generation, 1);
        state
            .accept(DecisionResponse {
                request: first.clone(),
                outcome: Ok(with_snapshot(ReadSnapshot::from(10))),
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
            outcome: Ok(with_snapshot(ReadSnapshot::from(98))),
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
            outcome: Ok(with_snapshot(ReadSnapshot::from(97))),
        };
        assert_eq!(
            state.accept(wrong_filter),
            Err(DecisionStaleRejection::ChangedFilter)
        );
        assert_eq!(state.page().unwrap().snapshot_id, ReadSnapshot::from(10));

        let late_first = DecisionResponse {
            request: first,
            outcome: Ok(with_snapshot(ReadSnapshot::from(96))),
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
            outcome: Ok(with_snapshot(ReadSnapshot::from(95))),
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
                outcome: Ok(with_snapshot(ReadSnapshot::from(30))),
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
            outcome: Ok(with_snapshot(ReadSnapshot::from(94))),
        };
        assert_eq!(
            state.accept(stale_owner_same_generation),
            Err(DecisionStaleRejection::DifferentOwner)
        );
        assert_eq!(state.page().unwrap().snapshot_id, ReadSnapshot::from(30));
    }

    #[test]
    fn snapshot_drift_is_rejected_instead_of_mixed_into_the_page() {
        let scratch = Scratch::new("fence-drift");
        let source = ExtensionId::parse("harness.synthetic-drift").unwrap();
        let base = sample_page(&scratch, &source);
        let with_snapshot = |snapshot: ReadSnapshot| {
            let mut page = base.clone();
            page.snapshot_id = snapshot;
            page
        };
        let mut state = DecisionHomeState::new();
        let first = state.begin(DecisionPageRequest::Newest);
        state
            .accept(DecisionResponse {
                request: first,
                outcome: Ok(with_snapshot(ReadSnapshot::from(20))),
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
            outcome: Ok(with_snapshot(ReadSnapshot::from(21))),
        };
        assert_eq!(
            state.accept(drifted),
            Err(DecisionStaleRejection::SnapshotDrift)
        );
        assert_eq!(state.page().unwrap().snapshot_id, ReadSnapshot::from(20));

        let store = Store::open_read_only(&scratch.path).unwrap();
        let mut broken = cursor.clone();
        broken.position.snapshot_id = ReadSnapshot::new(999, None);
        let options =
            DecisionPageOptions::saved().with_page(DecisionPageRequest::AfterSessions(broken));
        let mut publish_calls = 0;
        let failure = load_decision_progressively(
            &store,
            &scratch.path,
            &options,
            &AtomicBool::new(false),
            &mut |_| {
                publish_calls += 1;
                true
            },
        )
        .unwrap_err();
        assert!(failure.is_snapshot_drift());
        assert!(matches!(
            failure.kind,
            DecisionFailureKind::SnapshotDrift {
                expected: Some(_),
                ..
            }
        ));
        assert_eq!(publish_calls, 0);

        let mut wrong_source = cursor;
        wrong_source.source = DecisionSourceScope::One("harness.synthetic-other".into());
        let options = DecisionPageOptions::saved()
            .with_page(DecisionPageRequest::AfterSessions(wrong_source));
        let failure = load_decision_progressively(
            &store,
            &scratch.path,
            &options,
            &AtomicBool::new(false),
            &mut |_| panic!("continuation mismatch must not publish"),
        )
        .unwrap_err();
        assert_eq!(failure.kind, DecisionFailureKind::ContinuationMismatch);
    }

    #[test]
    fn progressive_summary_then_full_are_accepted_through_generation_fence() {
        let scratch = Scratch::new("fence-progressive");
        let source = ExtensionId::parse("harness.synthetic-fence-progressive").unwrap();
        commit(
            &scratch.path,
            &source,
            &[lifecycle(
                &source,
                "session-progressive-fence",
                None,
                "turn-progressive-fence",
                "start",
                "running",
                10,
            )],
        );
        let store = Store::open_read_only(&scratch.path).unwrap();
        let options = DecisionPageOptions::saved();
        let summary =
            load_decision_summary_page(&store, &scratch.path, &options, &AtomicBool::new(false))
                .unwrap();
        let full =
            load_decision_page(&store, &scratch.path, &options, &AtomicBool::new(false)).unwrap();
        assert!(summary.evidence_pending);
        assert!(!full.evidence_pending);
        let mut state = DecisionHomeState::new();
        let request = state.begin(DecisionPageRequest::Newest);
        state
            .accept(DecisionResponse {
                request: request.clone(),
                outcome: Ok(summary),
            })
            .unwrap();
        assert!(state.page().unwrap().evidence_pending);
        assert_eq!(state.page().unwrap().snapshot_id, full.snapshot_id);
        state
            .accept(DecisionResponse {
                request,
                outcome: Ok(full.clone()),
            })
            .unwrap();
        assert!(!state.page().unwrap().evidence_pending);
        assert_eq!(state.page().unwrap(), &full);

        let mut stale_key = state.key().clone();
        stale_key.generation = 0;
        let stale = DecisionResponse {
            request: DecisionRequest {
                key: stale_key,
                page: DecisionPageRequest::Newest,
            },
            outcome: Ok(full),
        };
        assert_eq!(
            state.accept(stale),
            Err(DecisionStaleRejection::ChangedGeneration)
        );
    }
}
