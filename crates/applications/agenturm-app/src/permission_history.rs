//! Read the permission projection without granting access to retained content.

use crate::{HistoryReader, Store, cockpit_workflows, inspector_activity, session_evidence};
use agenturm_kernel::{
    MetricRow, Observation, ObservationPage, ObservationQuery, ObservationScope, ReadSnapshot,
    Snapshot,
};
use agenturm_ui::{
    HistoryPage, PermissionEventRef, PermissionRoute, PermissionTimeline, RequestProof, WorkAnchor,
};
use std::path::Path;

const PAGE_SIZE: usize = 128;
const MAX_PAGES: usize = 8;
const CHANGED: &str = "Permission history changed or could not be verified. Reopen Permissions.";
const UNAVAILABLE: &str = "Permission history is unavailable at the selected snapshot. It may have expired; reopen Permissions.";
const EVENT_UNAVAILABLE: &str = "This exact permission event is unavailable at its saved snapshot.";
const REQUEST_UNAVAILABLE: &str = "This exact request is unavailable at its saved snapshot.";

pub(super) fn timeline(
    store: &impl HistoryReader,
    db: &Path,
    route: &PermissionRoute,
) -> Result<HistoryPage, String> {
    let opening = &route.proof;
    verify_history(store, db, opening)?;
    if let Some(request) = &route.request {
        if request.owner != route.owner
            || request.proof.history_identity != opening.history_identity
            || !same_history_range(request.proof.snapshot_id, opening.snapshot_id)
        {
            return Err(CHANGED.into());
        }
        let original = read_window(store, &route.owner, Some(request.proof.snapshot_id), false)?;
        let retained = original
            .rows
            .iter()
            .filter(|row| row.event_id == request.event_id)
            .max_by_key(|row| row.revision);
        if !retained.is_some_and(|row| {
            row.revision == request.revision
                && row.observed_at_unix_ns == request.timestamp
                && exact_owner(row, &request.owner)
                && cockpit_workflows::project_requests(std::slice::from_ref(row), &request.proof)
                    .iter()
                    .any(|entry| entry.kind == request.kind && entry.reason == request.reason)
        }) {
            return Err(REQUEST_UNAVAILABLE.into());
        }
    }

    let pinned = (!route.live).then_some(opening.snapshot_id);
    let permissions_only = route.owner.turn.is_none() && route.request.is_none();
    let window = read_window(store, &route.owner, pinned, permissions_only)?;
    if !same_history_range(opening.snapshot_id, window.snapshot) {
        return Err(CHANGED.into());
    }
    if route.live {
        // A fresh head must never rescue an expired opening proof. Check it
        // after reading the head, since retention can run during the scan.
        check_snapshot(store, &route.owner, opening.snapshot_id)?;
    }
    if let Some(request) = &route.request
        && request.proof.snapshot_id != opening.snapshot_id
    {
        check_snapshot(store, &route.owner, request.proof.snapshot_id)?;
    }
    verify_history(store, db, opening)?;

    let proof = RequestProof {
        snapshot_id: window.snapshot,
        history_identity: opening.history_identity.clone(),
    };
    let evidence = window.rows.iter().collect::<Vec<_>>();
    let mut events = session_evidence::permissions::project(
        &evidence,
        &route.owner,
        route.request.as_ref(),
        &proof,
    );
    // The roster opens a history of consent, newest first. In a request or
    // turn drill-down an outcome is supporting evidence only with an exact link.
    if permissions_only {
        events.reverse();
    } else {
        events.retain(|event| {
            event.kind != agenturm_ui::PermissionEventKind::Outcome
                || event.linked_request.is_some()
                || event.linked_decision.is_some()
        });
    }
    Ok(metadata_page(
        PermissionTimeline {
            events,
            proof,
            partial: window.partial,
        },
        false,
    ))
}

pub(super) fn event(
    store: &impl HistoryReader,
    db: &Path,
    reference: &PermissionEventRef,
) -> Result<HistoryPage, String> {
    let proof = &reference.proof;
    verify_history(store, db, proof)?;
    let mut window = read_window(store, &reference.owner, Some(proof.snapshot_id), false)?;
    if window.partial
        && !window
            .rows
            .iter()
            .any(|row| row.event_id == reference.event_id && row.revision == reference.revision)
    {
        window = read_window(store, &reference.owner, Some(proof.snapshot_id), true)?;
    }
    let row = window
        .rows
        .iter()
        .find(|row| {
            row.event_id == reference.event_id
                && row.revision == reference.revision
                && exact_owner(row, &reference.owner)
        })
        .ok_or(EVENT_UNAVAILABLE)?;
    // Ticket 15 only exposes a legacy pause with selected-request context.
    // Reconstruct that context from this exact retained row, not from a label.
    let legacy = matches!(row.kind, agenturm_kernel::ObservationKind::Lifecycle { .. })
        .then(|| cockpit_workflows::project_requests(std::slice::from_ref(row), proof).pop())
        .flatten();
    let evidence = window.rows.iter().collect::<Vec<_>>();
    let selected =
        session_evidence::permissions::project(&evidence, &reference.owner, legacy.as_ref(), proof)
            .into_iter()
            .find(|event| &event.reference == reference)
            .ok_or(EVENT_UNAVAILABLE)?;
    verify_history(store, db, proof)?;
    Ok(metadata_page(
        PermissionTimeline {
            events: vec![selected],
            proof: proof.clone(),
            partial: window.partial,
        },
        true,
    ))
}

fn same_history_range(opening: ReadSnapshot, later: ReadSnapshot) -> bool {
    opening.incarnation() == later.incarnation() && opening.watermark() <= later.watermark()
}

fn verify_history(
    store: &impl HistoryReader,
    db: &Path,
    proof: &RequestProof,
) -> Result<(), String> {
    let Some(identity) = proof.history_identity.as_deref() else {
        return Err(CHANGED.into());
    };
    if store.workspace_history_identity().as_deref() != Some(identity) {
        return Err(CHANGED.into());
    }
    // As with request-status refresh, the local reader can still hold the
    // previous inode open. Remote/broker reads already use a bound reader.
    if store.session_title_store().is_some()
        && !Store::open_read_only(db).ok().is_some_and(|current| {
            current.workspace_history_identity().as_deref() == Some(identity)
                && current.read_incarnation().ok() == Some(proof.snapshot_id.incarnation())
        })
    {
        return Err(CHANGED.into());
    }
    Ok(())
}

fn scoped_query(
    owner: &WorkAnchor,
    snapshot: Option<ReadSnapshot>,
    limit: usize,
) -> ObservationQuery {
    ObservationQuery {
        harness_id: Some(owner.source.clone()),
        session_id: Some(owner.session.clone()),
        snapshot_id: snapshot,
        ..ObservationQuery::latest(limit)
    }
}

fn scoped_page(
    store: &impl HistoryReader,
    owner: &WorkAnchor,
    query: &ObservationQuery,
    permissions_only: bool,
) -> Result<ObservationPage, String> {
    let page = if permissions_only {
        store.query_projected_history(
            query,
            &agenturm_kernel::retained_history::HistoryProjection::Permissions,
            owner.turn.as_deref(),
            owner.turn.as_ref().map(|_| owner.worker.as_deref()),
        )
    } else {
        match owner.turn.as_deref() {
            Some(turn) => {
                store.query_worker_turn_observations(query, turn, owner.worker.as_deref())
            }
            // The session projection can also display wider grants from another
            // worker. Ticket 15 handles that scope; the UI receives metadata only.
            None => store.query_observations(query),
        }
    }
    .map_err(|_| UNAVAILABLE)?;
    if query
        .snapshot_id
        .is_some_and(|expected| page.snapshot_id != expected)
        || page.observations.len() > query.limit
        || page.observations.iter().any(|row| {
            row.harness_id.as_str() != owner.source
                || row.identity.session_id.as_deref() != Some(owner.session.as_str())
                || (owner.turn.is_some() && !exact_owner(row, owner))
        })
    {
        return Err(CHANGED.into());
    }
    Ok(page)
}

fn exact_owner(row: &Observation, owner: &WorkAnchor) -> bool {
    row.identity.scope == ObservationScope::Session
        && row.harness_id.as_str() == owner.source
        && row.identity.session_id.as_deref() == Some(owner.session.as_str())
        && row.identity.turn_id == owner.turn
        && row.identity.worker_id == owner.worker
}

fn check_snapshot(
    store: &impl HistoryReader,
    owner: &WorkAnchor,
    snapshot: ReadSnapshot,
) -> Result<(), String> {
    scoped_page(store, owner, &scoped_query(owner, Some(snapshot), 1), false).map(|_| ())
}

struct Window {
    rows: Vec<Observation>,
    snapshot: ReadSnapshot,
    partial: bool,
}

fn read_window(
    store: &impl HistoryReader,
    owner: &WorkAnchor,
    pinned: Option<ReadSnapshot>,
    permissions_only: bool,
) -> Result<Window, String> {
    let mut query = scoped_query(owner, pinned, PAGE_SIZE);
    let mut rows = Vec::new();
    for index in 0..MAX_PAGES {
        let page = scoped_page(store, owner, &query, permissions_only)?;
        let next = page.older_position();
        let snapshot = page.snapshot_id;
        if page.has_more && (next.is_none() || next == query.before) {
            return Err(CHANGED.into());
        }
        rows.extend(page.observations);
        if !page.has_more || index + 1 == MAX_PAGES {
            return Ok(Window {
                rows,
                snapshot,
                partial: page.has_more,
            });
        }
        query.snapshot_id = Some(snapshot);
        query.before = next;
    }
    unreachable!("nonempty bounded history scan")
}

fn metadata_page(mut timeline: PermissionTimeline, is_event: bool) -> HistoryPage {
    for event in &mut timeline.events {
        // Only admitted decision metadata for a main session is public
        // here. Worker target/capability can carry private source text.
        if event.reference.owner.worker.is_some() {
            event.fields.retain(|row| {
                matches!(
                    row.label.as_str(),
                    "Request" | "Scope" | "Origin" | "Coverage" | "Association"
                )
            });
        }
    }
    let mut snapshot = Snapshot {
        history_snapshot_id: timeline.proof.snapshot_id,
        observations_truncated: timeline.partial,
        ..Snapshot::default()
    };
    let mut rows = vec![MetricRow {
        label: "Current authority".into(),
        value: "Not established by recorded events · historical decisions are dated history".into(),
    }];
    if is_event && let Some(event) = timeline.events.first() {
        rows.push(MetricRow {
            label: "Recorded event".into(),
            value: event.label.clone(),
        });
        rows.extend(event.fields.iter().cloned());
    }
    let pane = session_evidence::insert_pane(
        &mut snapshot,
        "app.permission-history",
        if is_event {
            "Permission event"
        } else {
            "Permissions"
        },
        rows,
    );
    let mut page = inspector_activity::overview_page(snapshot);
    page.initial_pane = Some(pane);
    page.history_identity = timeline.proof.history_identity.clone();
    page.features.permission_timeline = Some(Box::new(timeline));
    page
}

#[cfg(test)]
mod tests;
