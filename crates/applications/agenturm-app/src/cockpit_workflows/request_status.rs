//! Refresh only the open request. This is not a pending-list reconciliation:
//! disappearance, including from the native bridge, does not prove an answer.

use super::{MAX_REQUESTS, event_position, project_requests, same_request};
use crate::HistoryReader;
use agenturm_kernel::native_attention::{NativeAttentionKind, is_attention_event_id};
use agenturm_kernel::retained_history::HistoryProjection;
use agenturm_kernel::{
    ExtensionId, Observation, ObservationKind, ObservationPage, ObservationQuery, ReadSnapshot,
};
use agenturm_store::Store;
use agenturm_store::native_attention::{NativeAttentionPending, NativeAttentionQuery};
use agenturm_ui::{RequestEntry, RequestLiveStatus, WorkResult};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

const PAGE_SIZE: usize = 128;
const MAX_PAGES: usize = 8;

pub(super) fn read(
    store: &impl HistoryReader,
    db: &Path,
    request: Box<RequestEntry>,
    stop: &AtomicBool,
) -> WorkResult {
    let mut watermark = None;
    let mut status = status_at_head(store, &request, stop, &mut watermark)
        .unwrap_or(RequestLiveStatus::Incomplete);
    // The workspace's local lane can still hold the previous inode open.
    // Remote and broker readers already fence reads to their bound history.
    if let Some(head) = watermark
        && store.session_title_store().is_some()
        && !Store::open_read_only(db).ok().is_some_and(|current| {
            current.workspace_history_identity() == request.proof.history_identity
                && current.read_incarnation().ok() == Some(head.incarnation())
        })
    {
        watermark = None;
        status = RequestLiveStatus::Incomplete;
    }
    WorkResult::RequestStatus {
        request,
        watermark,
        status,
    }
}

fn status_at_head(
    store: &impl HistoryReader,
    request: &RequestEntry,
    stop: &AtomicBool,
    watermark: &mut Option<ReadSnapshot>,
) -> Option<RequestLiveStatus> {
    let opening = request.proof.snapshot_id;
    if request.proof.history_identity.is_none()
        || request.proof.history_identity != store.workspace_history_identity()
    {
        return None;
    }
    let turn = request.owner.turn.as_deref()?;
    let scoped_page = |query: &ObservationQuery| {
        if stop.load(Ordering::Acquire) {
            return None;
        }
        // This projection suppresses superseded lifecycle revisions even when
        // a correction moved the event outside the selected worker/turn.
        let page = store
            .query_projected_history(
                query,
                &HistoryProjection::WorkflowAlerts,
                Some(turn),
                Some(request.owner.worker.as_deref()),
            )
            .ok()?;
        (query
            .snapshot_id
            .is_none_or(|expected| expected == page.snapshot_id)
            && page
                .observations
                .iter()
                .all(|row| exact_owner(row, request)))
        .then_some(page)
    };
    let mut query = ObservationQuery {
        harness_id: Some(request.owner.source.clone()),
        session_id: Some(request.owner.session.clone()),
        ..ObservationQuery::latest(PAGE_SIZE)
    };
    let current = scoped_page(&query)?;
    let head = current.snapshot_id;
    if opening.incarnation() != head.incarnation() || head.watermark() < opening.watermark() {
        return None;
    }
    *watermark = Some(head);

    let bridge = is_attention_event_id(&request.event_id)
        .then_some(match request.reason.as_str() {
            "native_approval_request" => Some(NativeAttentionKind::ApprovalRequested),
            "native_user_input_request" => Some(NativeAttentionKind::ReplyRequested),
            _ => None,
        })
        .flatten();
    let native_occurrence = |snapshot_id, kind| -> Option<NativeAttentionPending> {
        if stop.load(Ordering::Acquire) || request.revision != 0 {
            return None;
        }
        // The bridge's retained compatibility reader only accepts a source
        // and session filter. Accept positive membership at the exact scope;
        // an absent entry is inconclusive, even on an untruncated page.
        let page = store
            .query_native_attention(&NativeAttentionQuery {
                source_id: Some(ExtensionId::parse(request.owner.source.clone()).ok()?),
                session_id: Some(request.owner.session.clone()),
                snapshot_id: Some(snapshot_id),
                limit: MAX_REQUESTS,
                include_receiver_clock: false,
            })
            .ok()?;
        if page.snapshot_id != snapshot_id {
            return None;
        }
        page.pending.into_iter().find(|row| {
            row.event_id == request.event_id
                && row.receipt_time_unix_ns == request.timestamp
                && row.kind == kind
                && row.scope.source_id == request.owner.source
                && row.scope.session_id == request.owner.session
                && row.scope.worker_id == request.owner.worker
                && row.scope.turn_id == turn
        })
    };
    let occurrence = |row: &Observation| {
        row.event_id == request.event_id
            && row.revision == request.revision
            && row.observed_at_unix_ns == request.timestamp
            && project_requests(std::slice::from_ref(row), &request.proof)
                .first()
                .is_some_and(|candidate| {
                    same_request(request, candidate) && request.reason == candidate.reason
                })
    };
    let source_time = if let Some(kind) = bridge {
        native_occurrence(opening, kind)?.source_time_unix_ns
    } else {
        query.snapshot_id = Some(opening);
        let original = if opening == head {
            current.clone()
        } else {
            scoped_page(&query)?
        };
        if !scan(
            original,
            query.clone(),
            request.timestamp,
            &scoped_page,
            occurrence,
        )? {
            return None;
        }
        Some(request.timestamp)
    };

    let mut resume = false;
    let mut terminal: Option<(u64, String, RequestLiveStatus)> = None;
    let mut present = false;
    if let Some(at) = source_time {
        query.snapshot_id = Some(head);
        scan(current, query, at, &scoped_page, |row| {
            if bridge.is_none() && occurrence(row) {
                present = true;
            }
            let position = (row.observed_at_unix_ns, event_position(&row.event_id));
            if row.event_id != request.event_id
                && (row.observed_at_unix_ns > at
                    || (bridge.is_none() && position > (at, event_position(&request.event_id))))
                && let ObservationKind::Lifecycle { state, .. } = &row.kind
            {
                let end = match state.as_str() {
                    "running" | "started" | "restored" => {
                        resume = true;
                        None
                    }
                    "completed" | "ended" | "failed" | "interrupted" => {
                        Some(RequestLiveStatus::ForReview)
                    }
                    "cancelled" | "canceled" => Some(RequestLiveStatus::Resolved),
                    _ => None,
                };
                if let Some(end) = end
                    && terminal.as_ref().is_none_or(|(prior_at, prior_id, _)| {
                        position > (*prior_at, event_position(prior_id))
                    })
                {
                    terminal = Some((position.0, row.event_id.clone(), end));
                }
            }
            false
        })?;
    }
    if let Some((_, _, end)) = terminal {
        return Some(end);
    }
    if let Some(kind) = bridge {
        // Session running is not a matched answer for an identified bridge
        // request. Keep positive evidence until its own closure or turn end.
        return native_occurrence(head, kind).map(|_| RequestLiveStatus::Pending);
    }
    if resume {
        return Some(RequestLiveStatus::Working);
    }
    present.then_some(RequestLiveStatus::Pending)
}

fn exact_owner(row: &Observation, request: &RequestEntry) -> bool {
    row.harness_id.as_str() == request.owner.source
        && row.identity.scope == agenturm_kernel::ObservationScope::Session
        && row.identity.session_id.as_deref() == Some(request.owner.session.as_str())
        && row.identity.worker_id == request.owner.worker
        && row.identity.turn_id == request.owner.turn
}

/// Return early on a positive occurrence, or cover the whole time interval
/// in which a transition could have happened. A budget cap is not coverage.
fn scan(
    mut page: ObservationPage,
    mut query: ObservationQuery,
    since: u64,
    fetch: &impl Fn(&ObservationQuery) -> Option<ObservationPage>,
    mut visit: impl FnMut(&Observation) -> bool,
) -> Option<bool> {
    for index in 0..MAX_PAGES {
        if page.observations.iter().rev().any(&mut visit) {
            return Some(true);
        }
        if !page.has_more {
            return Some(false);
        }
        let before = page.older_position()?;
        if before.observed_at_unix_ns < since {
            return Some(false);
        }
        if index + 1 == MAX_PAGES || query.before.as_ref() == Some(&before) {
            return None;
        }
        query.before = Some(before);
        page = fetch(&query)?;
    }
    None
}
