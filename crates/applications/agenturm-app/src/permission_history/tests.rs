use super::*;
use crate::{AgenturmApp, WorkspaceRequest, WorkspaceResponse, workspace_response};
use agenturm_kernel::native_review::{NativeRequest, NativeRequestKind, NativeRequestState};
use agenturm_kernel::permission::{
    PermissionDecision, PermissionDecisionKind, PermissionOrigin, PermissionScope,
};
use agenturm_kernel::{ExtensionId, ObservationIdentity, ObservationKind, ObservationStore};
use agenturm_ui::{HistorySelection, PermissionEventKind};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

const SOURCE: &str = "fixture.permission";
const SECRET: &str = "private-worker-command-output";

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "agenturm-permission-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn owner() -> WorkAnchor {
    WorkAnchor {
        source: SOURCE.into(),
        session: "id-001".into(),
        worker: Some("id-002".into()),
        turn: Some("id-003".into()),
    }
}

fn fact(owner: &WorkAnchor, id: &str, at: u64, kind: ObservationKind) -> Observation {
    let mut identity = ObservationIdentity::session(&owner.session);
    identity.turn_id = owner.turn.clone();
    identity.worker_id = owner.worker.clone();
    identity.operation_id = Some("id-004".into());
    Observation {
        harness_id: ExtensionId::parse(owner.source.clone()).unwrap(),
        event_id: id.into(),
        revision: 0,
        identity,
        observed_at_unix_ns: at,
        kind,
    }
}

fn initial(store: &mut Store) -> (PermissionRoute, PermissionRoute) {
    let owner = owner();
    let request_id = "a".repeat(64);
    let request = fact(
        &owner,
        "id-005",
        10,
        ObservationKind::NativeRequest(NativeRequest {
            request_id: request_id.clone(),
            request_kind: NativeRequestKind::Approval,
            state: NativeRequestState::Requested,
        }),
    );
    store
        .commit(SOURCE, None, "r1", std::slice::from_ref(&request))
        .unwrap();
    let opening = RequestProof {
        snapshot_id: store
            .query_observations(&ObservationQuery::latest(1))
            .unwrap()
            .snapshot_id,
        history_identity: store.workspace_history_identity(),
    };
    let mut selected = cockpit_workflows::project_requests(&[request], &opening)
        .pop()
        .unwrap();
    selected.command = Some(SECRET.into());
    let decision = fact(
        &owner,
        "id-006",
        20,
        ObservationKind::PermissionDecision(PermissionDecision {
            request_id: Some(request_id),
            decision: PermissionDecisionKind::Allowed,
            capability: SECRET.into(),
            target: SECRET.into(),
            scope: PermissionScope::Once,
            origin: PermissionOrigin::User,
        }),
    );
    store.commit(SOURCE, Some("r1"), "r2", &[decision]).unwrap();
    let head = RequestProof {
        snapshot_id: store
            .query_observations(&ObservationQuery::latest(1))
            .unwrap()
            .snapshot_id,
        history_identity: store.workspace_history_identity(),
    };
    (
        PermissionRoute {
            owner: owner.clone(),
            request: Some(selected),
            proof: opening,
            live: true,
        },
        PermissionRoute {
            owner,
            request: None,
            proof: head,
            live: false,
        },
    )
}

fn load(store: &Store, db: &Path, selection: HistorySelection) -> Result<HistoryPage, String> {
    workspace_response(
        &mut AgenturmApp::default_composition(),
        store,
        db,
        WorkspaceRequest::History {
            selection,
            before: None,
            include_reviews: false,
        },
        || None,
        &AtomicBool::new(false),
    )
    .map(|reply| match reply {
        WorkspaceResponse::History(page) => page,
        _ => panic!("expected history"),
    })
}

fn read_timeline(store: &Store, db: &Path, route: &PermissionRoute) -> Result<HistoryPage, String> {
    load(
        store,
        db,
        HistorySelection::PermissionTimeline(Box::new(route.clone())),
    )
}

fn read_event(store: &Store, db: &Path, event: &PermissionEventRef) -> Result<HistoryPage, String> {
    load(
        store,
        db,
        HistorySelection::PermissionEvent(Box::new(event.clone())),
    )
}

fn shown(page: &HistoryPage) -> &PermissionTimeline {
    assert!(page.snapshot.observations.is_empty());
    assert!(page.turns.is_empty());
    assert!(page.operation_details.is_empty());
    assert!(page.operation_tables.is_empty());
    assert!(page.evidence_tables.is_empty());
    assert!(page.private_telemetry_history.is_none());
    assert!(page.features.mcp_inventory.is_none());
    let pane = &page.snapshot.panes[page.initial_pane.as_ref().unwrap()];
    assert!(
        pane.rows.iter().any(|row| row.label == "Current authority"
            && row.value.starts_with("Not established"))
    );
    let timeline = page.features.permission_timeline.as_deref().unwrap();
    assert!(!format!("{pane:?}{timeline:?}").contains(SECRET));
    assert_eq!(page.history_identity, timeline.proof.history_identity);
    assert_eq!(
        page.snapshot.history_snapshot_id,
        timeline.proof.snapshot_id
    );
    timeline
}

#[test]
fn permission_history_agrees_from_request_and_review_and_keeps_exact_events_pinned() {
    let scratch = Scratch::new();
    let db = scratch.0.join("history.sqlite");
    let mut store = Store::open(&db).unwrap();
    let (request, archived_review) = initial(&mut store);
    let opened = read_timeline(&store, &db, &request).unwrap();
    let first = shown(&opened);
    assert_eq!(
        first
            .events
            .iter()
            .map(|event| event.kind)
            .collect::<Vec<_>>(),
        [PermissionEventKind::Request, PermissionEventKind::Decision]
    );
    let decision = first.events[1].reference.clone();
    let original_request = first.events[0].reference.clone();
    assert_eq!(
        first.events[1].linked_request.as_ref(),
        Some(&original_request)
    );
    assert_eq!(
        shown(&read_event(&store, &db, &original_request).unwrap()).events[0].reference,
        original_request
    );

    let outcome = || ObservationKind::Tool {
        category: "shell".into(),
        result: "succeeded".into(),
        operation: None,
    };
    let unrelated = [
        (
            WorkAnchor {
                worker: None,
                ..owner()
            },
            "id-007",
        ),
        (
            WorkAnchor {
                turn: Some("id-009".into()),
                ..owner()
            },
            "id-008",
        ),
        (
            WorkAnchor {
                session: "id-010".into(),
                ..owner()
            },
            "id-011",
        ),
    ];
    let mut later = unrelated
        .into_iter()
        .map(|(owner, id)| fact(&owner, id, 29, outcome()))
        .collect::<Vec<_>>();
    later.push(fact(&owner(), "id-012", 30, outcome()));
    let mut terminal = fact(
        &owner(),
        "id-013",
        35,
        ObservationKind::Lifecycle {
            state: "completed".into(),
            reason_code: None,
        },
    );
    terminal.identity.operation_id = None;
    later.push(terminal);
    store.commit(SOURCE, Some("r2"), "r3", &later).unwrap();

    let refreshed = read_timeline(&store, &db, &request).unwrap();
    let refreshed = shown(&refreshed);
    assert_eq!(refreshed.events.len(), 3);
    assert_eq!(refreshed.events[1].reference.event_id, decision.event_id);
    assert_eq!(refreshed.events[1].reference.revision, decision.revision);
    assert_eq!(
        refreshed.events[2].linked_decision.as_ref(),
        Some(&refreshed.events[1].reference)
    );
    assert_eq!(refreshed.events[2].label, "Execution succeeded");
    let completed_review = PermissionRoute {
        proof: refreshed.proof.clone(),
        ..archived_review.clone()
    };
    let review_page = read_timeline(&store, &db, &completed_review).unwrap();
    let review = shown(&review_page);
    assert_eq!(review.events.len(), 3);
    for (a, b) in refreshed.events[1..].iter().zip(&review.events[1..]) {
        assert_eq!(a.reference, b.reference);
        assert_eq!(a.fields, b.fields);
        assert_eq!(a.label, b.label);
    }
    assert_eq!(
        shown(&read_timeline(&store, &db, &archived_review).unwrap())
            .events
            .len(),
        2
    );
    let pinned = read_event(&store, &db, &decision).unwrap();
    assert_eq!(shown(&pinned).events[0].reference, decision);
    let pinned_result = read_event(&store, &db, &review.events[2].reference).unwrap();
    assert_eq!(shown(&pinned_result).events[0].label, "Execution succeeded");

    let mut correction = fact(
        &owner(),
        "id-006",
        40,
        ObservationKind::Tool {
            category: "shell".into(),
            result: "denied".into(),
            operation: None,
        },
    );
    correction.revision = 1;
    store
        .commit(SOURCE, Some("r3"), "r4", &[correction])
        .unwrap();
    assert_eq!(
        shown(&read_event(&store, &db, &decision).unwrap()).events[0].label,
        "Allowed"
    );
    let invalid = PermissionEventRef {
        revision: 1,
        ..decision
    };
    assert_eq!(
        read_event(&store, &db, &invalid).err().as_deref(),
        Some(EVENT_UNAVAILABLE)
    );
}

#[test]
fn permission_history_rejects_expired_unbound_and_cross_history_references() {
    let scratch = Scratch::new();
    let db = scratch.0.join("history.sqlite");
    let replacement_db = scratch.0.join("replacement.sqlite");
    let mut store = Store::open(&db).unwrap();
    let (request, review) = initial(&mut store);
    let page = read_timeline(&store, &db, &request).unwrap();
    let decision = shown(&page).events[1].reference.clone();
    let mut replacement = Store::open(&replacement_db).unwrap();
    initial(&mut replacement);
    let backup_db = scratch.0.join("backup.sqlite");
    store.backup_to(&backup_db).unwrap();
    let backup = Store::open_read_only(&backup_db).unwrap();
    assert_eq!(
        backup.workspace_history_identity(),
        review.proof.history_identity
    );
    assert_ne!(
        backup.read_incarnation().unwrap(),
        review.proof.snapshot_id.incarnation()
    );
    for result in [
        read_timeline(&replacement, &replacement_db, &request),
        read_event(&replacement, &replacement_db, &decision),
        read_timeline(&store, &replacement_db, &review),
        read_timeline(&backup, &backup_db, &request),
        read_event(&backup, &backup_db, &decision),
        read_timeline(
            &store,
            &db,
            &PermissionRoute {
                proof: RequestProof {
                    history_identity: None,
                    ..review.proof.clone()
                },
                ..review.clone()
            },
        ),
    ] {
        assert_eq!(result.err().as_deref(), Some(CHANGED));
    }
    let wrong_owner = PermissionEventRef {
        owner: WorkAnchor {
            worker: None,
            ..owner()
        },
        ..decision.clone()
    };
    assert_eq!(
        read_event(&store, &db, &wrong_owner).err().as_deref(),
        Some(EVENT_UNAVAILABLE)
    );
    let mut wrong_request = request.clone();
    wrong_request.request.as_mut().unwrap().event_id = "id-099".into();
    assert_eq!(
        read_timeline(&store, &db, &wrong_request).err().as_deref(),
        Some(REQUEST_UNAVAILABLE)
    );

    store.prune_observations_before(15).unwrap();
    for result in [
        read_timeline(&store, &db, &request),
        read_timeline(&store, &db, &review),
        read_timeline(
            &store,
            &db,
            &PermissionRoute {
                live: true,
                ..review.clone()
            },
        ),
        read_event(&store, &db, &decision),
    ] {
        assert_eq!(result.err().as_deref(), Some(UNAVAILABLE));
    }
}

#[test]
fn session_permissions_find_an_older_decision_behind_execution_activity() {
    let scratch = Scratch::new();
    let db = scratch.0.join("history.sqlite");
    let mut store = Store::open(&db).unwrap();
    let (_, mut route) = initial(&mut store);
    let mut cursor = "r2".to_owned();
    for batch in 0..9 {
        let rows = (0..128)
            .map(|n| {
                let at = 100 + batch * 128 + n;
                let kind = if n == 0 {
                    ObservationKind::NativeRequest(NativeRequest {
                        request_kind: NativeRequestKind::UserInput,
                        request_id: "c".repeat(64),
                        state: NativeRequestState::Requested,
                    })
                } else {
                    ObservationKind::Tool {
                        category: "shell".into(),
                        result: "succeeded".into(),
                        operation: None,
                    }
                };
                fact(&owner(), &format!("noise-{at}"), at, kind)
            })
            .collect::<Vec<_>>();
        let next = format!("page-{batch}");
        store.commit(SOURCE, Some(&cursor), &next, &rows).unwrap();
        cursor = next;
    }
    route.owner.turn = None;
    route.live = true;
    let page = read_timeline(&store, &db, &route).unwrap();
    let history = shown(&page);
    assert_eq!(
        history.events.iter().map(|e| e.kind).collect::<Vec<_>>(),
        [PermissionEventKind::Decision, PermissionEventKind::Request]
    );
    assert!(!history.partial);
    assert_eq!(
        shown(&read_event(&store, &db, &history.events[0].reference).unwrap()).events[0].label,
        "Allowed"
    );
}

#[test]
fn permission_history_keeps_worker_metadata_sanitized_and_history_dated() {
    let proof = RequestProof {
        snapshot_id: 7.into(),
        history_identity: Some("fixture-history".into()),
    };
    let mut timeline = PermissionTimeline {
        events: vec![
            agenturm_ui::PermissionEvent {
                reference: PermissionEventRef {
                    owner: WorkAnchor {
                        source: SOURCE.into(),
                        session: "main-session".into(),
                        worker: None,
                        turn: None,
                    },
                    event_id: "decision-main".into(),
                    revision: 0,
                    proof: proof.clone(),
                },
                linked_request: None,
                linked_decision: None,
                kind: PermissionEventKind::Decision,
                timestamp: 100,
                label: "Allowed".into(),
                fields: vec![
                    MetricRow {
                        label: "Capability".into(),
                        value: SECRET.into(),
                    },
                    MetricRow {
                        label: "Target".into(),
                        value: SECRET.into(),
                    },
                    MetricRow {
                        label: "Scope".into(),
                        value: "Once".into(),
                    },
                    MetricRow {
                        label: "Origin".into(),
                        value: "User".into(),
                    },
                ],
            },
            agenturm_ui::PermissionEvent {
                reference: PermissionEventRef {
                    owner: owner(),
                    event_id: "decision-worker".into(),
                    revision: 0,
                    proof: proof.clone(),
                },
                linked_request: None,
                linked_decision: None,
                kind: PermissionEventKind::Decision,
                timestamp: 101,
                label: "Allowed".into(),
                fields: vec![
                    MetricRow {
                        label: "Capability".into(),
                        value: SECRET.into(),
                    },
                    MetricRow {
                        label: "Target".into(),
                        value: SECRET.into(),
                    },
                    MetricRow {
                        label: "Scope".into(),
                        value: "Once".into(),
                    },
                    MetricRow {
                        label: "Origin".into(),
                        value: "User".into(),
                    },
                ],
            },
        ],
        proof: proof.clone(),
        partial: false,
    };
    timeline.events[0].reference.proof = proof.clone();
    let page = metadata_page(timeline, false);
    let timeline = page.features.permission_timeline.as_deref().unwrap();
    assert_eq!(timeline.events.len(), 2);
    assert_eq!(
        timeline.events[0]
            .fields
            .iter()
            .map(|row| row.label.as_str())
            .collect::<Vec<_>>(),
        vec!["Capability", "Target", "Scope", "Origin"],
        "main-session dated decision keeps admitted metadata"
    );
    assert_eq!(
        timeline.events[1]
            .fields
            .iter()
            .map(|row| row.label.as_str())
            .collect::<Vec<_>>(),
        vec!["Scope", "Origin"],
        "worker-scoped capability and target never leak into metadata"
    );
    assert!(
        !format!("{:?}", timeline.events[1]).contains(SECRET),
        "worker-scoped metadata cannot leak capability or target"
    );
    let pane = &page.snapshot.panes[page.initial_pane.as_ref().unwrap()];
    assert!(pane.rows.iter().any(|row| row.label == "Current authority"
        && row.value
            == "Not established by recorded events · historical decisions are dated history"));
}
