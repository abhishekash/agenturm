use super::*;
use agenturm_kernel::ExtensionId;
use agenturm_kernel::evidence_contracts::{
    CaptureClassCoverage, CaptureCoverage, CaptureReason, CaptureScope, CaptureState,
};
use agenturm_kernel::exception_candidates::{ExceptionCategory, ExceptionKind};
use agenturm_kernel::native_review::NativeRequestKind;
use agenturm_kernel::work_summary::{
    CheckFact, CheckResult, CoverageState, EvidenceCoverage, FactRef, OutcomeState,
    PendingRequestReason, PendingRequestSummary, ReportedChangeFact, ReportedChangesSummary,
    SourceSessionKey, SourceSessionSummary, SummaryValue, TurnWorkerKey, VerificationStatus,
    VerificationSummary, WorkSummary, WorkSummaryScope,
};
use crossterm::event::KeyCode;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::style::Color;
use serde_json::Value;
use std::process::Command;

const BASE_NS: u64 = 1_798_621_200_000_000_000;
const SECOND_NS: u64 = 1_000_000_000;

fn at(seconds: u64) -> u64 {
    BASE_NS + seconds * SECOND_NS
}
const JOURNEYS_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../test-support/fixtures/decision_journeys/journeys.json"
));
const THEME_CHILD_ENV: &str = "AGENTURM_INBOX_THEME_CHILD";

fn source_id(value: &str) -> ExtensionId {
    ExtensionId::parse(value).expect("valid synthetic source id")
}

fn scope(
    source: &str,
    session: &str,
    worker: Option<&str>,
    turn: Option<&str>,
) -> agenturm_kernel::exception_candidates::ExceptionScope {
    agenturm_kernel::exception_candidates::ExceptionScope {
        source_id: source_id(source),
        session_id: Some(session.to_owned()),
        worker_id: worker.map(str::to_owned),
        turn_id: turn.map(str::to_owned),
    }
}

fn fact(
    scope: &agenturm_kernel::exception_candidates::ExceptionScope,
    event: &str,
    observed_at_unix_ns: u64,
) -> FactRef {
    FactRef {
        source_id: scope.source_id.clone(),
        session_id: scope.session_id.clone(),
        worker_id: scope.worker_id.clone(),
        turn_id: scope.turn_id.clone(),
        operation_id: None,
        event_id: event.to_owned(),
        revision: 0,
        observed_at_unix_ns: Some(observed_at_unix_ns),
        snapshot_id: Some(7.into()),
    }
}

fn base_summary(
    scope: &agenturm_kernel::exception_candidates::ExceptionScope,
    observed: u64,
) -> WorkSummary {
    WorkSummary {
        contract_version: 1,
        scope: WorkSummaryScope {
            source_session: SourceSessionKey {
                source_id: scope.source_id.clone(),
                session_id: scope.session_id.clone().unwrap_or_default(),
            },
            turn_worker: Some(TurnWorkerKey {
                worker_id: scope.worker_id.clone(),
                turn_id: scope.turn_id.clone(),
            }),
            snapshot_id: Some(7.into()),
        },
        task: SummaryValue::Unknown,
        source_session: SourceSessionSummary {
            recorded_state: SummaryValue::Unknown,
            relationship: SummaryValue::Unknown,
            updated_at_unix_ns: Some(observed),
        },
        turn_worker: SummaryValue::Unknown,
        latest_action: SummaryValue::Unknown,
        pending_request: SummaryValue::Unknown,
        reported_changes: SummaryValue::Unknown,
        verification: SummaryValue::Unknown,
        outcome: SummaryValue::Unknown,
        usage: SummaryValue::Unknown,
        evidence_refs: Vec::new(),
        evidence_coverage: EvidenceCoverage {
            state: CoverageState::Complete,
            page_truncated: false,
            collection_truncated: false,
            retained_observations: Some(1),
            receipt_sequence: Some(1),
            snapshot_id: Some(7.into()),
            reasons: Vec::new(),
        },
    }
}

fn failed_check_summary(
    scope: &agenturm_kernel::exception_candidates::ExceptionScope,
    category: &str,
    event: &str,
    observed: u64,
) -> WorkSummary {
    let mut summary = base_summary(scope, observed);
    summary.verification = SummaryValue::Known(VerificationSummary {
        status: VerificationStatus::Failed,
        checks_total: SummaryValue::Known(1),
        failed_checks: SummaryValue::Known(1),
        checks: vec![CheckFact {
            category: category.to_owned(),
            result: CheckResult::Failed,
            fact: fact(scope, event, observed),
        }],
        checks_truncated: false,
    });
    summary
}

fn running_summary(
    scope: &agenturm_kernel::exception_candidates::ExceptionScope,
    event: &str,
    observed: u64,
) -> WorkSummary {
    let mut summary = base_summary(scope, observed);
    summary.outcome = SummaryValue::Known(agenturm_kernel::work_summary::OutcomeSummary {
        state: OutcomeState::Running,
        reason_code: None,
        fact: fact(scope, event, observed),
    });
    summary
}

fn pending_summary(
    scope: &agenturm_kernel::exception_candidates::ExceptionScope,
    event: &str,
    observed: u64,
    reason: PendingRequestReason,
) -> WorkSummary {
    let mut summary = base_summary(scope, observed);
    summary.pending_request = SummaryValue::Known(PendingRequestSummary {
        kind: Some(NativeRequestKind::Approval),
        reason,
        seen: Some(false),
        fact: fact(scope, event, observed),
    });
    summary
}

fn partial_capture(
    scope: &agenturm_kernel::exception_candidates::ExceptionScope,
    reasons: Vec<CaptureReason>,
    classes: Vec<CaptureClassCoverage>,
) -> CaptureCoverage {
    CaptureCoverage {
        scope: CaptureScope {
            source_id: scope.source_id.clone(),
            session_id: scope.session_id.clone(),
            worker_id: scope.worker_id.clone(),
            turn_id: scope.turn_id.clone(),
            snapshot_id: Some(7.into()),
        },
        state: CaptureState::Partial,
        evidence: EvidenceCoverage {
            state: CoverageState::Partial,
            page_truncated: false,
            collection_truncated: false,
            retained_observations: None,
            receipt_sequence: None,
            snapshot_id: Some(7.into()),
            reasons: Vec::new(),
        },
        classes,
        classes_truncated: false,
        reasons,
    }
}

fn render_terminal(state: &InboxState, width: u16, height: u16) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| draw(frame, state)).unwrap();
    terminal
}

fn rendered(state: &InboxState, width: u16, height: u16) -> String {
    let mut state = state.clone();
    state.set_viewport(width, height);
    let terminal = render_terminal(&state, width, height);
    let buffer = terminal.backend().buffer();
    (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

type CatalogEntry<'a> = (
    &'a str,
    &'a str,
    Option<&'a str>,
    &'a str,
    Option<&'a str>,
    &'a str,
    Option<&'a str>,
);

fn simple_catalog(entries: &[CatalogEntry<'_>]) -> InboxCatalog {
    let mut catalog = InboxCatalog::default();
    for &(source, session, worker, task, project, runtime, worker_name) in entries {
        catalog.insert_source(source, runtime);
        catalog.insert_owner(
            source,
            session,
            worker,
            InboxOwner::new(task, project, runtime, worker_name),
        );
    }
    catalog
}

fn four_category_state() -> InboxState {
    let working_new = scope(
        "harness.fixture",
        "session-working-new",
        None,
        Some("turn-w1"),
    );
    let working_old = scope(
        "harness.fixture",
        "session-working-old",
        None,
        Some("turn-w2"),
    );
    let request = scope("harness.fixture", "session-request", None, Some("turn-r"));
    let failure = scope("harness.fixture", "session-failure", None, Some("turn-f"));
    let collection = scope(
        "harness.fixture",
        "session-collection",
        None,
        Some("turn-c"),
    );
    let summaries = vec![
        running_summary(&working_old, "run-old", at(100)),
        running_summary(&working_new, "run-new", at(200)),
        pending_summary(
            &request,
            "request-open",
            at(50),
            PendingRequestReason::Approval,
        ),
        failed_check_summary(&failure, "test", "check-failed", at(300)),
    ];
    let capture = partial_capture(&collection, vec![CaptureReason::PageLimited], Vec::new());
    let reduction = agenturm_kernel::exception_candidates::reduce_exception_candidates(
        &summaries,
        &[capture],
        false,
    );
    let catalog = simple_catalog(&[
        (
            "harness.fixture",
            "session-working-new",
            None,
            "Working newer",
            Some("payments-web"),
            "Pi",
            None,
        ),
        (
            "harness.fixture",
            "session-working-old",
            None,
            "Working older",
            Some("payments-web"),
            "Pi",
            None,
        ),
        (
            "harness.fixture",
            "session-request",
            None,
            "Approval task",
            Some("payments-api"),
            "Pi",
            None,
        ),
        (
            "harness.fixture",
            "session-failure",
            None,
            "Checkout review",
            Some("payments-web"),
            "Pi",
            None,
        ),
        (
            "harness.fixture",
            "session-collection",
            None,
            "Collection task",
            Some("payments-web"),
            "Pi",
            None,
        ),
    ]);
    InboxState::from_reduction(
        &reduction,
        &catalog,
        &InboxRouteLookup::default(),
        InboxAvailability::Ready,
    )
}

#[test]
fn queue_keeps_one_row_per_category_action_first_and_all_running_agents_reachable() {
    let mut state = four_category_state();
    state.set_viewport(120, 30);
    let categories = state
        .queue()
        .items()
        .map(|item| item.category)
        .collect::<Vec<_>>();
    assert_eq!(
        categories,
        vec![
            ExceptionCategory::NeedsResponse,
            ExceptionCategory::ReadyForReview,
            ExceptionCategory::Working,
            ExceptionCategory::Working,
            ExceptionCategory::CollectionAttention,
        ]
    );
    let counts = state.queue().counts();
    assert_eq!(counts.working, 2);
    assert_eq!(counts.needs_response, 1);
    assert_eq!(counts.ready_for_review, 1);
    assert_eq!(counts.collection_attention, 1);
    // All is the run queue; Capture is its own tab and never crowds out runs.
    assert_eq!(counts.total(), 4);
    assert_eq!(state.presentation(), InboxPresentation::Partial);

    let screen = rendered(&state, 120, 30);
    for heading in ["Needs you", "Review", "Working", "Capture"] {
        assert!(screen.contains(heading), "missing {heading}:\n{screen}");
    }
    assert!(screen.contains("Working newer"), "{screen}");
    assert!(!screen.contains("harness.fixture"), "{screen}");
    assert!(!screen.contains("session-working-new"), "{screen}");

    // The blocking request leads; all other runs stay reachable by exact ID.
    assert_eq!(
        state.selected_item().map(|item| item.task.as_str()),
        Some("Approval task")
    );
    assert_eq!(state.handle_key(KeyCode::Down), InboxEvent::None);
    assert_eq!(
        state.selected_item().map(|item| item.task.as_str()),
        Some("Checkout review")
    );
    let older_id = state
        .queue()
        .items()
        .find(|item| item.task == "Working older")
        .map(|item| item.id.clone())
        .unwrap();
    state.handle_key(KeyCode::Down);
    state.handle_key(KeyCode::Down);
    assert_eq!(
        state.selected_item().map(|item| item.task.as_str()),
        Some("Working older")
    );

    // Direct category filters use the same human order as the queue.
    state.handle_key(KeyCode::Char('1'));
    assert_eq!(state.filter(), InboxFilter::NeedsResponse);
    assert_eq!(
        state.selected_item().map(|item| item.task.as_str()),
        Some("Approval task")
    );
    state.handle_key(KeyCode::Char('2'));
    assert_eq!(state.filter(), InboxFilter::ReadyForReview);
    assert_eq!(
        state.selected_item().map(|item| item.task.as_str()),
        Some("Checkout review")
    );
    state.handle_key(KeyCode::Char('3'));
    assert_eq!(state.filter(), InboxFilter::Working);
    assert_eq!(
        state.selected_item().map(|item| item.task.as_str()),
        Some("Working newer")
    );
    assert!(state.select_id(&older_id));
    assert_eq!(state.selected_id(), Some(&older_id));
    state.handle_key(KeyCode::Char('4'));
    assert_eq!(state.filter(), InboxFilter::CollectionAttention);
    assert_eq!(
        state.selected_item().map(|item| item.task.as_str()),
        Some("Collection task")
    );
    state.handle_key(KeyCode::Char('0'));
    assert_eq!(state.filter(), InboxFilter::All);
}

#[test]
fn empty_loading_partial_unauthorized_and_filter_empty_explain_the_next_action() {
    let catalog = InboxCatalog::default();
    let empty_reduction =
        agenturm_kernel::exception_candidates::reduce_exception_candidates(&[], &[], false);
    let empty_queue = InboxQueue::build(&empty_reduction, &catalog, &InboxRouteLookup::default());

    let empty = InboxState::new(empty_queue.clone(), InboxAvailability::Ready);
    assert_eq!(empty.presentation(), InboxPresentation::Empty);
    let screen = rendered(&empty, 60, 18);
    let flat_screen = flat(&screen);
    assert!(flat_screen.contains("All clear"), "{screen}");
    assert!(
        flat_screen.contains("No runs need review · Esc back to Agents"),
        "{screen}"
    );

    let loading = InboxState::new(empty_queue.clone(), InboxAvailability::Loading);
    assert_eq!(loading.presentation(), InboxPresentation::Loading);
    let flat_screen = flat(&rendered(&loading, 60, 18));
    assert!(
        flat_screen.contains("Loading saved evidence"),
        "{flat_screen}"
    );
    assert!(flat_screen.contains("Esc back"), "{flat_screen}");

    let unauthorized = InboxState::new(
        empty_queue.clone(),
        InboxAvailability::Unauthorized {
            reason: InboxUnauthorizedReason::PermissionDenied,
        },
    );
    assert_eq!(
        unauthorized.presentation(),
        InboxPresentation::Unauthorized {
            reason: InboxUnauthorizedReason::PermissionDenied
        }
    );
    let flat_screen = flat(&rendered(&unauthorized, 60, 18));
    assert!(flat_screen.contains("Permission denied"), "{flat_screen}");
    assert!(
        flat_screen.contains("existing grant controls or Esc back"),
        "{flat_screen}"
    );

    let mut partial = four_category_state();
    partial.set_viewport(60, 18);
    assert_eq!(partial.presentation(), InboxPresentation::Partial);
    let flat_screen = flat(&rendered(&partial, 60, 18));
    assert!(flat_screen.contains("Partial history"), "{flat_screen}");
    assert!(
        !flat_screen.contains("Partial evidence · review"),
        "coverage warning consumed the queue:\n{flat_screen}"
    );

    let mut filtered_empty = InboxState::new(
        InboxQueue::build(
            &agenturm_kernel::exception_candidates::reduce_exception_candidates(
                &[failed_check_summary(
                    &scope("harness.fixture", "session-failure", None, Some("turn-f")),
                    "test",
                    "check-failed",
                    BASE_NS,
                )],
                &[],
                false,
            ),
            &simple_catalog(&[(
                "harness.fixture",
                "session-failure",
                None,
                "Checkout review",
                Some("payments-web"),
                "Pi",
                None,
            )]),
            &InboxRouteLookup::default(),
        ),
        InboxAvailability::Ready,
    );
    filtered_empty.handle_key(KeyCode::Char('1'));
    assert_eq!(
        filtered_empty.presentation(),
        InboxPresentation::FilterEmpty
    );
    let flat_screen = flat(&rendered(&filtered_empty, 60, 18));
    assert!(flat_screen.contains("No runs here"), "{flat_screen}");
    assert!(flat_screen.contains("0 show all"), "{flat_screen}");
}

#[test]
fn ordering_is_frozen_selection_stays_by_exact_id_and_pending_reorder_is_labeled() {
    let a_scope = scope("harness.fixture", "session-a", None, Some("turn-a"));
    let b_scope = scope("harness.fixture", "session-b", None, Some("turn-b"));
    let c_scope = scope("harness.fixture", "session-c", None, Some("turn-c"));
    let catalog = simple_catalog(&[
        (
            "harness.fixture",
            "session-a",
            None,
            "Task A",
            Some("payments-web"),
            "Pi",
            None,
        ),
        (
            "harness.fixture",
            "session-b",
            None,
            "Task B",
            Some("payments-api"),
            "Claude Code",
            None,
        ),
        (
            "harness.fixture",
            "session-c",
            None,
            "Task C",
            Some("payments-mobile"),
            "Codex",
            None,
        ),
    ]);
    let first = agenturm_kernel::exception_candidates::reduce_exception_candidates(
        &[
            failed_check_summary(&a_scope, "test", "check-a", at(200)),
            failed_check_summary(&b_scope, "test", "check-b", at(100)),
        ],
        &[],
        false,
    );
    let mut state = InboxState::from_reduction(
        &first,
        &catalog,
        &InboxRouteLookup::default(),
        InboxAvailability::Ready,
    );
    state.set_viewport(80, 24);
    let a_id = state
        .queue()
        .items()
        .find(|item| item.task == "Task A")
        .map(|item| item.id.clone())
        .unwrap();
    assert_eq!(state.selected_id(), Some(&a_id));
    assert_eq!(state.handle_key(KeyCode::Enter), InboxEvent::OpenInspector);
    assert_eq!(state.view(), InboxView::Inspector);
    let origin = state.origin().cloned().expect("origin captured");
    assert_eq!(origin.selected.as_ref(), Some(&a_id));

    // A newer failure changes the canonical order to C, B, A while the
    // operator is inspecting; displayed order and exact selection freeze.
    let second = agenturm_kernel::exception_candidates::reduce_exception_candidates(
        &[
            failed_check_summary(&a_scope, "test", "check-a", at(200)),
            failed_check_summary(&b_scope, "test", "check-b", at(100)),
            failed_check_summary(&c_scope, "test", "check-c", at(300)),
        ],
        &[],
        false,
    );
    let canonical_second = second
        .candidates
        .iter()
        .map(|candidate| candidate.id.clone())
        .collect::<Vec<_>>();
    state.apply_update(
        InboxQueue::build(&second, &catalog, &InboxRouteLookup::default()),
        InboxAvailability::Ready,
    );
    assert!(state.pending_reorder());
    assert_eq!(state.selected_id(), Some(&a_id));
    assert_eq!(
        state.selected_item().map(|item| item.task.as_str()),
        Some("Task A")
    );
    assert_eq!(state.view(), InboxView::Inspector);
    let frozen_tasks = state
        .frozen_order()
        .iter()
        .filter_map(|id| state.queue().item(id))
        .map(|item| item.task.as_str())
        .collect::<Vec<_>>();
    assert_eq!(frozen_tasks, vec!["Task A", "Task B", "Task C"]);
    let screen = rendered(&state, 80, 24);
    assert!(flat(&screen).contains("New items"), "{screen}");
    assert!(
        flat(&screen).contains("R refresh") || flat(&screen).contains("New items"),
        "{screen}"
    );

    assert!(state.apply_pending_order());
    assert!(!state.pending_reorder());
    assert_eq!(state.frozen_order(), canonical_second.as_slice());
    assert_eq!(state.selected_id(), Some(&a_id));
    assert_eq!(
        state.selected_item().map(|item| item.task.as_str()),
        Some("Task A")
    );

    // Removing the selected exact ID drops its detail and keeps the nearest
    // row instead of showing stale evidence from another owner.
    let third = agenturm_kernel::exception_candidates::reduce_exception_candidates(
        &[
            failed_check_summary(&b_scope, "test", "check-b", at(100)),
            failed_check_summary(&c_scope, "test", "check-c", at(300)),
        ],
        &[],
        false,
    );
    state.apply_update(
        InboxQueue::build(&third, &catalog, &InboxRouteLookup::default()),
        InboxAvailability::Ready,
    );
    assert_ne!(state.selected_id(), Some(&a_id));
    assert_eq!(state.view(), InboxView::Queue);
    assert!(
        state
            .notice()
            .is_some_and(|notice| notice.contains("left the queue")),
        "{:?}",
        state.notice()
    );
    let screen = rendered(&state, 80, 24);
    assert!(!screen.contains("Task A"), "{screen}");
    assert!(
        screen.contains("Task B") || screen.contains("Task C"),
        "{screen}"
    );
}

#[test]
fn late_response_for_previous_run_is_dropped_and_back_restores_origin() {
    let fixture = fixture_value();
    let journey = fixture_journey(&fixture, "late_read_a_to_b");
    let (reduction, catalog, routes) = fixture_reduction(journey);
    let mut state =
        InboxState::from_reduction(&reduction, &catalog, &routes, InboxAvailability::Ready);
    state.set_viewport(80, 24);
    let a_id = state
        .queue()
        .items()
        .find(|item| {
            item.scope.source_id.as_str() == "harness.pi.journey-alpha"
                && item.scope.session_id.as_deref() == Some("session-late-a")
        })
        .map(|item| item.id.clone())
        .expect("A candidate");
    let b_id = state
        .queue()
        .items()
        .find(|item| item.task == "Release notes")
        .map(|item| item.id.clone())
        .expect("B candidate");
    assert!(state.select_id(&a_id));
    state.handle_key(KeyCode::Char('2'));
    assert_eq!(state.filter(), InboxFilter::ReadyForReview);
    assert!(state.select_id(&a_id));
    state.set_viewport(80, 24);
    assert_eq!(state.handle_key(KeyCode::Enter), InboxEvent::OpenInspector);
    let origin = state.origin().cloned().expect("origin");
    assert_eq!(origin.selected.as_ref(), Some(&a_id));
    assert_eq!(origin.filter, InboxFilter::ReadyForReview);
    assert!(!origin.show_references);
    assert_eq!(origin.snapshot_id, Some(7.into()));
    let request_a = state.begin_detail_refresh().expect("detail request A");
    assert_eq!(request_a.candidate_id, a_id);
    assert_eq!(request_a.snapshot_id, Some(7.into()));

    // Navigate to B while the A detail/route response is still in flight.
    assert!(state.select_id(&b_id));
    assert_eq!(state.selected_id(), Some(&b_id));
    assert_ne!(state.selection_generation(), request_a.selection_generation);
    let late_a = InboxDetailResponse {
        candidate_id: a_id.clone(),
        scope: request_a.scope.clone(),
        snapshot_id: request_a.snapshot_id,
        native_return: Some(InboxNativeReturn::VerifiedLiveTarget),
    };
    assert_eq!(
        state.accept_detail_response(&request_a, &late_a),
        Err(InboxStaleRejection::ChangedGeneration)
    );
    assert_eq!(state.selected_id(), Some(&b_id));
    let b_item = state.selected_item().unwrap();
    assert_eq!(b_item.task, "Release notes");
    assert_eq!(b_item.action.kind, InboxActionKind::InspectReviewChronology);
    assert_eq!(b_item.native_return, InboxNativeReturn::Unknown);
    let screen = flat(&rendered(&state, 80, 24));
    assert!(screen.contains("Release notes"), "{screen}");
    assert!(
        !screen.contains("Return to the verified native terminal"),
        "{screen}"
    );
    assert!(!screen.contains("Checkout review"), "{screen}");

    // Back restores A plus filter, scroll, reference toggle and snapshot.
    assert_eq!(state.handle_key(KeyCode::Esc), InboxEvent::Back);
    assert_eq!(state.view(), InboxView::Queue);
    assert_eq!(state.selected_id(), Some(&a_id));
    assert_eq!(state.filter(), InboxFilter::ReadyForReview);
    assert_eq!(state.show_references(), origin.show_references);
    assert_eq!(state.scroll(), origin.scroll);
    assert!(state.origin().is_none());
}

#[test]
fn native_return_state_is_typed_truthful_and_never_guessed_or_executed() {
    let fixture = fixture_value();
    let vanished = fixture_journey(&fixture, "vanished_native_target");
    let (reduction, catalog, routes) = fixture_reduction(vanished);
    let mut state =
        InboxState::from_reduction(&reduction, &catalog, &routes, InboxAvailability::Ready);
    state.set_viewport(80, 24);
    let item = state.selected_item().expect("selected request");
    assert_eq!(item.kind, ExceptionKind::PendingRequest);
    assert_eq!(item.action.kind, InboxActionKind::CopySafeResumeFallback);
    assert!(item.action.copy_only);
    assert!(item.action.recheck_before_handoff);
    assert!(
        !item.action.kind.is_verified_native_return(),
        "vanished target must not become a live return"
    );
    assert!(
        item.action.label.contains("Copy resume command"),
        "{}",
        item.action.label
    );
    assert!(
        item.route_note.is_some(),
        "route limitation must be explicit"
    );
    assert!(item.reason.contains("native target vanished"));
    assert_eq!(state.handle_key(KeyCode::Enter), InboxEvent::OpenInspector);
    let inspector = flat(&rendered(&state, 80, 24));
    assert!(
        inspector.contains("Next action") && inspector.contains("Copy resume command"),
        "{inspector}"
    );
    let activation = match state.handle_key(KeyCode::Enter) {
        InboxEvent::Activate(request) => *request,
        other => panic!("expected activation, got {other:?}"),
    };
    assert_eq!(
        activation.action.kind,
        InboxActionKind::CopySafeResumeFallback
    );
    assert!(activation.action.copy_only);

    // Exact owner key isolation: a worker never inherits a session live route.
    let pending_scope = scope("harness.fixture", "session-p", None, Some("turn-p"));
    let worker_scope = scope(
        "harness.fixture",
        "session-p",
        Some("worker-1"),
        Some("turn-w"),
    );
    let summaries = vec![
        pending_summary(
            &pending_scope,
            "request-p",
            at(0),
            PendingRequestReason::Approval,
        ),
        pending_summary(
            &worker_scope,
            "request-w",
            at(0),
            PendingRequestReason::Approval,
        ),
    ];
    let reduction =
        agenturm_kernel::exception_candidates::reduce_exception_candidates(&summaries, &[], false);
    let catalog = simple_catalog(&[
        (
            "harness.fixture",
            "session-p",
            None,
            "Pending task",
            Some("payments-web"),
            "Pi",
            None,
        ),
        (
            "harness.fixture",
            "session-p",
            Some("worker-1"),
            "Pending task",
            Some("payments-web"),
            "Pi",
            Some("Blue"),
        ),
    ]);
    let mut routes = InboxRouteLookup::default();
    routes.insert(
        "harness.fixture",
        "session-p",
        None,
        InboxNativeReturn::VerifiedLiveTarget,
    );
    let mut state =
        InboxState::from_reduction(&reduction, &catalog, &routes, InboxAvailability::Ready);
    let session_item = state
        .queue()
        .items()
        .find(|item| item.scope.worker_id.is_none())
        .unwrap();
    assert_eq!(
        session_item.action.kind,
        InboxActionKind::VerifiedNativeReturn
    );
    assert!(session_item.action.recheck_before_handoff);
    assert!(!session_item.action.copy_only);
    let worker_item = state
        .queue()
        .items()
        .find(|item| item.scope.worker_id.is_some())
        .unwrap();
    assert_eq!(worker_item.action.kind, InboxActionKind::InspectRequest);
    assert!(!worker_item.action.kind.is_verified_native_return());
    assert!(worker_item.route_note.is_some());

    // A detail response accepted for the live selection refreshes only that
    // exact item; a changed snapshot is stale and rejected.
    let request = state.begin_detail_refresh().unwrap();
    let wrong_snapshot = InboxDetailResponse {
        candidate_id: request.candidate_id.clone(),
        scope: request.scope.clone(),
        snapshot_id: Some(8.into()),
        native_return: None,
    };
    assert_eq!(
        state.accept_detail_response(&request, &wrong_snapshot),
        Err(InboxStaleRejection::ChangedSnapshot)
    );
    let current = state.begin_detail_refresh().unwrap();
    let accepted = InboxDetailResponse {
        candidate_id: current.candidate_id.clone(),
        scope: current.scope.clone(),
        snapshot_id: current.snapshot_id,
        native_return: Some(InboxNativeReturn::AmbiguousTarget { candidates: 2 }),
    };
    assert_eq!(state.accept_detail_response(&current, &accepted), Ok(()));
    let item = state.selected_item().unwrap();
    assert_eq!(item.scope.worker_id, None);
    assert_eq!(item.action.kind, InboxActionKind::InspectRequest);
    assert!(item.native_return.limitation_note().is_some());

    // A worker never acquires a live route from a late/detail response.
    let worker_id = state
        .queue()
        .items()
        .find(|item| item.scope.worker_id.is_some())
        .map(|item| item.id.clone())
        .unwrap();
    assert!(state.select_id(&worker_id));
    let worker_request = state.begin_detail_refresh().unwrap();
    let worker_accepted = InboxDetailResponse {
        candidate_id: worker_request.candidate_id.clone(),
        scope: worker_request.scope.clone(),
        snapshot_id: worker_request.snapshot_id,
        native_return: Some(InboxNativeReturn::VerifiedLiveTarget),
    };
    assert_eq!(
        state.accept_detail_response(&worker_request, &worker_accepted),
        Ok(())
    );
    let worker_item = state.selected_item().unwrap();
    assert_eq!(
        worker_item.native_return,
        InboxNativeReturn::UnsupportedWorker
    );
    assert_eq!(worker_item.action.kind, InboxActionKind::InspectRequest);
    assert!(!worker_item.action.kind.is_verified_native_return());
}

#[test]
fn technical_references_stay_behind_the_toggle_and_ordinary_view_never_shows_raw_ids() {
    let fixture = fixture_value();
    let journey = fixture_journey(&fixture, "same_title_three_sources");
    let (reduction, catalog, routes) = fixture_reduction(journey);
    let mut state =
        InboxState::from_reduction(&reduction, &catalog, &routes, InboxAvailability::Ready);
    let target = fixture_selected_id(&state, journey, None);
    assert!(state.select_id(&target));
    let technical = fixture_technical_values(journey);
    assert!(!technical.is_empty());
    let ordinary = rendered(&state, 80, 24);
    for value in &technical {
        assert!(
            !ordinary.contains(value),
            "ordinary queue exposed raw reference {value}:\n{ordinary}"
        );
    }
    state.set_viewport(120, 30);
    assert_eq!(state.handle_key(KeyCode::Enter), InboxEvent::OpenInspector);
    let ordinary = rendered(&state, 120, 30);
    for value in &technical {
        assert!(
            !ordinary.contains(value),
            "ordinary inspector exposed raw reference {value}:\n{ordinary}"
        );
    }
    assert!(ordinary.contains("# show notes and references"));
    assert_eq!(state.handle_key(KeyCode::Char('#')), InboxEvent::None);
    assert!(state.show_references());
    let with_refs = rendered(&state, 120, 30);
    assert!(with_refs.contains("References"), "{with_refs}");
    assert!(
        with_refs.contains("harness.pi.journey-alpha"),
        "{with_refs}"
    );
    assert!(with_refs.contains("session-shared-7c1e"), "{with_refs}");
    assert!(with_refs.contains("check-alpha-failed"), "{with_refs}");
    state.handle_key(KeyCode::Char('#'));
    assert!(!state.show_references());
    let ordinary_again = rendered(&state, 120, 30);
    for value in &technical {
        assert!(
            !ordinary_again.contains(value),
            "reference toggle off exposed {value}:\n{ordinary_again}"
        );
    }
}

fn fixture_value() -> Value {
    serde_json::from_str(JOURNEYS_JSON).expect("synthetic decision-journey fixture")
}

fn fixture_journey<'a>(fixture: &'a Value, id: &str) -> &'a Value {
    fixture["journeys"]
        .as_array()
        .expect("journeys array")
        .iter()
        .find(|entry| entry["id"].as_str() == Some(id))
        .unwrap_or_else(|| panic!("missing fixture journey {id}"))
}

fn fact_from_json(value: &Value) -> FactRef {
    serde_json::from_value(value.clone()).expect("valid fixture FactRef")
}

fn check_from_json(value: &Value) -> CheckFact {
    serde_json::from_value(value.clone()).expect("valid fixture CheckFact")
}

fn capture_from_json(value: &Value) -> CaptureCoverage {
    serde_json::from_value(value.clone()).expect("valid fixture CaptureCoverage")
}

fn scope_from_fact(fact: &FactRef) -> agenturm_kernel::exception_candidates::ExceptionScope {
    agenturm_kernel::exception_candidates::ExceptionScope {
        source_id: fact.source_id.clone(),
        session_id: Some(fact.session_id.clone().unwrap_or_default()),
        worker_id: fact.worker_id.clone(),
        turn_id: fact.turn_id.clone(),
    }
}

fn check_summary(
    scope: &agenturm_kernel::exception_candidates::ExceptionScope,
    check: CheckFact,
) -> WorkSummary {
    let failed = check.result == CheckResult::Failed;
    let mut summary = base_summary(scope, check.fact.observed_at_unix_ns.unwrap_or(0));
    summary.verification = SummaryValue::Known(VerificationSummary {
        status: if failed {
            VerificationStatus::Failed
        } else {
            VerificationStatus::Passed
        },
        checks_total: SummaryValue::Known(1),
        failed_checks: SummaryValue::Known(u64::from(failed)),
        checks: vec![check],
        checks_truncated: false,
    });
    summary
}

fn fixture_reduction(
    journey: &Value,
) -> (
    agenturm_kernel::exception_candidates::ExceptionReduction,
    InboxCatalog,
    InboxRouteLookup,
) {
    let id = journey["id"].as_str().expect("journey id");
    let checks = journey["checks"]
        .as_array()
        .map(|checks| checks.iter().map(check_from_json).collect::<Vec<_>>())
        .unwrap_or_default();
    let captures = journey["capture"]
        .as_array()
        .map(|captures| captures.iter().map(capture_from_json).collect::<Vec<_>>())
        .unwrap_or_default();
    let mut summaries = Vec::new();
    match id {
        "fail_pass_later_edit" => {
            let failed = checks
                .iter()
                .find(|check| check.result == CheckResult::Failed)
                .cloned()
                .expect("failed check");
            let passed = checks
                .iter()
                .find(|check| check.result == CheckResult::Passed)
                .cloned()
                .expect("passed check");
            let edit = fact_from_json(&journey["facts"]["later_edit"]);
            let scope = scope_from_fact(&edit);
            let mut summary = base_summary(&scope, edit.observed_at_unix_ns.unwrap_or(0));
            summary.outcome = SummaryValue::Known(agenturm_kernel::work_summary::OutcomeSummary {
                state: OutcomeState::Completed,
                reason_code: None,
                fact: edit.clone(),
            });
            summary.verification = SummaryValue::Known(VerificationSummary {
                status: VerificationStatus::Stale,
                checks_total: SummaryValue::Known(2),
                failed_checks: SummaryValue::Known(1),
                checks: vec![failed, passed],
                checks_truncated: false,
            });
            summary.reported_changes = SummaryValue::Known(ReportedChangesSummary {
                records_total: SummaryValue::Known(1),
                added: SummaryValue::Unknown,
                updated: SummaryValue::Unknown,
                deleted: SummaryValue::Unknown,
                moved: SummaryValue::Unknown,
                reported_targets: SummaryValue::Known(1),
                records: vec![ReportedChangeFact {
                    evidence: agenturm_kernel::work_summary::ChangeEvidence::ReportedTarget,
                    added: SummaryValue::Unknown,
                    updated: SummaryValue::Unknown,
                    deleted: SummaryValue::Unknown,
                    moved: SummaryValue::Unknown,
                    files: SummaryValue::Unknown,
                    fact: edit,
                }],
                records_truncated: false,
            });
            summaries.push(summary);
        }
        "exact_same_revision_pass" => {
            let pass = checks.first().cloned().expect("passing check");
            let scope = scope_from_fact(&pass.fact);
            let mut summary = base_summary(&scope, pass.fact.observed_at_unix_ns.unwrap_or(0));
            summary.verification = SummaryValue::Known(VerificationSummary {
                status: VerificationStatus::Passed,
                checks_total: SummaryValue::Known(1),
                failed_checks: SummaryValue::Known(0),
                checks: vec![pass.clone()],
                checks_truncated: false,
            });
            summary.outcome = SummaryValue::Known(agenturm_kernel::work_summary::OutcomeSummary {
                state: OutcomeState::Completed,
                reason_code: None,
                fact: pass.fact,
            });
            summaries.push(summary);
        }
        "completed_parent_failed_worker" => {
            let failed = fact_from_json(&journey["facts"]["worker_failed"]);
            let scope = scope_from_fact(&failed);
            let mut summary = base_summary(&scope, failed.observed_at_unix_ns.unwrap_or(0));
            summary.outcome = SummaryValue::Known(agenturm_kernel::work_summary::OutcomeSummary {
                state: OutcomeState::Failed,
                reason_code: None,
                fact: failed,
            });
            summaries.push(summary);
        }
        "vanished_native_target" => {
            let pending = fact_from_json(&journey["facts"]["pending_request"]);
            let scope = scope_from_fact(&pending);
            let mut summary = base_summary(&scope, pending.observed_at_unix_ns.unwrap_or(0));
            summary.pending_request = SummaryValue::Known(PendingRequestSummary {
                kind: Some(NativeRequestKind::Approval),
                reason: PendingRequestReason::Approval,
                seen: Some(false),
                fact: pending,
            });
            summaries.push(summary);
        }
        "late_read_a_to_b" => {
            let failed = checks.first().cloned().expect("A failed check");
            let a_scope = scope_from_fact(&failed.fact);
            summaries.push(check_summary(&a_scope, failed));
            let b_fact = fact_from_json(&journey["facts"]["b_completed"]);
            let b_scope = scope_from_fact(&b_fact);
            let mut b_summary = base_summary(&b_scope, b_fact.observed_at_unix_ns.unwrap_or(0));
            b_summary.outcome =
                SummaryValue::Known(agenturm_kernel::work_summary::OutcomeSummary {
                    state: OutcomeState::Completed,
                    reason_code: None,
                    fact: b_fact,
                });
            summaries.push(b_summary);
        }
        _ => {
            for check in checks {
                let scope = scope_from_fact(&check.fact);
                summaries.push(check_summary(&scope, check));
            }
        }
    }
    let reduction = agenturm_kernel::exception_candidates::reduce_exception_candidates(
        &summaries, &captures, false,
    );
    let catalog = fixture_catalog(journey);
    let routes = fixture_routes(journey);
    (reduction, catalog, routes)
}

fn fixture_catalog(journey: &Value) -> InboxCatalog {
    let mut catalog = InboxCatalog::default();
    let sources = journey["sources"].as_array().cloned().unwrap_or_default();
    for source in &sources {
        let source_id = source["source_id"].as_str().expect("source id");
        let session_id = source["session_id"].as_str().expect("session id");
        let task = source["task_title"].as_str().expect("task title");
        let project = source["project"].as_str();
        let runtime = source["provider_label"].as_str().expect("provider label");
        catalog.insert_source(source_id, runtime);
        catalog.insert_owner(
            source_id,
            session_id,
            None,
            InboxOwner::new(task, project, runtime, None),
        );
    }
    if let Some(workers) = journey["workers"].as_array() {
        for worker in workers {
            let source_id = worker["source_id"].as_str().expect("worker source");
            let session_id = worker["session_id"].as_str().expect("worker session");
            let worker_id = worker["worker_id"].as_str().expect("worker id");
            let name = worker["display_name"].as_str().expect("worker name");
            let source = sources.iter().find(|source| {
                source["source_id"].as_str() == Some(source_id)
                    && source["session_id"].as_str() == Some(session_id)
            });
            let (task, project, runtime) =
                source.map_or(("Untitled task", None, "Unknown runtime"), |source| {
                    (
                        source["task_title"].as_str().unwrap_or("Untitled task"),
                        source["project"].as_str(),
                        source["provider_label"]
                            .as_str()
                            .unwrap_or("Unknown runtime"),
                    )
                });
            catalog.insert_owner(
                source_id,
                session_id,
                Some(worker_id),
                InboxOwner::new(task, project, runtime, Some(name)),
            );
        }
    }
    catalog
}

fn fixture_routes(journey: &Value) -> InboxRouteLookup {
    let mut routes = InboxRouteLookup::default();
    if journey["native_target"].as_object().is_some() {
        let owner = &journey["decision"]["selected_owner"];
        let target = &journey["native_target"];
        let verified = target["verified_live_target"].as_bool().unwrap_or(false);
        let copy = target["copy_resume_allowed"].as_bool().unwrap_or(false);
        let state = if verified {
            InboxNativeReturn::VerifiedLiveTarget
        } else {
            InboxNativeReturn::StaleEvidence {
                target_vanished: target["state"].as_str() == Some("vanished"),
                copy_fallback: copy,
            }
        };
        routes.insert(
            owner["source_id"].as_str().expect("owner source"),
            owner["session_id"].as_str().expect("owner session"),
            owner["worker_id"].as_str(),
            state,
        );
    }
    routes
}

fn fixture_category(journey: &Value) -> ExceptionCategory {
    match journey["decision"]["category"]
        .as_str()
        .expect("decision category")
    {
        "needs_response" => ExceptionCategory::NeedsResponse,
        "working" => ExceptionCategory::Working,
        "ready_for_review" => ExceptionCategory::ReadyForReview,
        "collection_attention" => ExceptionCategory::CollectionAttention,
        other => panic!("unexpected fixture category {other}"),
    }
}

fn fixture_selected_id(
    state: &InboxState,
    journey: &Value,
    _turn_override: Option<&str>,
) -> agenturm_kernel::exception_candidates::ExceptionCandidateId {
    let owner = &journey["decision"]["selected_owner"];
    let source = owner["source_id"].as_str().expect("owner source");
    let session = owner["session_id"].as_str().expect("owner session");
    let worker = owner["worker_id"].as_str();
    let turn = owner["turn_id"].as_str();
    let category = fixture_category(journey);
    state
        .queue()
        .items()
        .find(|item| {
            item.scope.source_id.as_str() == source
                && item.scope.session_id.as_deref() == Some(session)
                && item.scope.worker_id.as_deref() == worker
                && item.scope.turn_id.as_deref() == turn
                && item.category == category
        })
        .map(|item| item.id.clone())
        .unwrap_or_else(|| {
            panic!(
                "missing fixture candidate for {} ({source}/{session}/{:?}/{:?})",
                journey["id"], worker, turn
            )
        })
}

fn fixture_technical_values(journey: &Value) -> Vec<String> {
    journey["decision"]["technical_references"]
        .as_object()
        .expect("technical references")
        .values()
        .filter_map(Value::as_str)
        .filter(|value| value.len() >= 4)
        .map(str::to_owned)
        .collect()
}

#[test]
fn er06_fixture_ordinary_views_lead_with_human_context_at_all_sizes() {
    let fixture = fixture_value();
    let journey_ids = [
        "same_title_three_sources",
        "worker_turn_reuse",
        "many_newer_non_failures",
        "fail_pass_later_edit",
        "exact_same_revision_pass",
        "completed_parent_failed_worker",
        "permission_denied",
        "metadata_only",
        "delayed_collector",
        "vanished_native_target",
        "late_read_a_to_b",
    ];
    let sizes = [(60, 18), (80, 24), (120, 30)];
    for id in journey_ids {
        let journey = fixture_journey(&fixture, id);
        let (reduction, catalog, routes) = fixture_reduction(journey);
        let mut state =
            InboxState::from_reduction(&reduction, &catalog, &routes, InboxAvailability::Ready);
        let target = fixture_selected_id(&state, journey, None);
        assert!(state.select_id(&target), "{id}: select target");
        let item = state.selected_item().expect("selected item").clone();
        let owner = &journey["decision"]["selected_owner"];
        let source = journey["sources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|source| {
                source["source_id"] == owner["source_id"]
                    && source["session_id"] == owner["session_id"]
            })
            .expect("selected source metadata");
        let task = source["task_title"].as_str().unwrap();
        let project = source["project"].as_str().unwrap();
        let provider = source["provider_label"].as_str().unwrap();
        assert_eq!(item.task, task, "{id}: task");
        assert!(
            item.owner.contains(project),
            "{id}: owner lacks project {}",
            item.owner
        );
        assert!(
            item.owner.contains(provider),
            "{id}: owner lacks runtime {}",
            item.owner
        );
        let worker_name = owner["worker_id"].as_str().and_then(|worker_id| {
            journey["workers"].as_array().and_then(|workers| {
                workers
                    .iter()
                    .find(|worker| {
                        worker["worker_id"].as_str() == Some(worker_id)
                            && worker["source_id"] == owner["source_id"]
                    })
                    .and_then(|worker| worker["display_name"].as_str())
            })
        });
        if let Some(worker_name) = worker_name {
            assert!(
                item.owner.contains(worker_name),
                "{id}: owner lacks worker display name {}",
                item.owner
            );
        }
        assert!(!item.reason.is_empty(), "{id}: reason");
        assert!(!item.action.label.is_empty(), "{id}: action");
        assert_eq!(
            item.human_time,
            journey["decision"]["human_time"].as_str().unwrap(),
            "{id}: human time"
        );
        let technical = fixture_technical_values(journey);

        // Queue view covers every required size, including a resize sequence
        // that must preserve exact selection and never expose raw references.
        for (width, height) in sizes {
            state.set_viewport(width, height);
            let queue_screen = rendered(&state, width, height);
            for value in &technical {
                assert!(
                    !queue_screen.contains(value),
                    "{id} at {width}x{height}: queue exposed raw reference {value}:\n{queue_screen}"
                );
            }
            let queue_flat = flat(&queue_screen);
            assert!(
                queue_flat.contains(task),
                "{id} at {width}x{height}: queue task"
            );
            assert!(
                queue_flat.contains(project),
                "{id} at {width}x{height}: queue project"
            );
            assert!(
                queue_flat.contains(provider),
                "{id} at {width}x{height}: queue runtime"
            );
            if let Some(worker_name) = worker_name {
                assert!(
                    queue_flat.contains(worker_name),
                    "{id} at {width}x{height}: queue worker name"
                );
            }
            let reason_prefix = item.reason.chars().take(20).collect::<String>();
            assert!(
                queue_flat.contains(&reason_prefix),
                "{id} at {width}x{height}: queue reason\n{queue_screen}"
            );
            // At compact sizes the queue stays dense: the action and exact
            // recorded time live one Enter away in the inspector.
            assert!(
                !queue_screen.to_ascii_lowercase().contains("canary"),
                "{id} at {width}x{height}: canary leaked"
            );
            assert!(
                !queue_screen.contains("__PRIVACY_CANARY__"),
                "{id} at {width}x{height}: privacy marker leaked"
            );
            assert_eq!(
                state.selected_id(),
                Some(&target),
                "{id}: selection after resize"
            );
        }
        state.set_viewport(80, 24);

        // Inspector renders the same ordinary lead order at every required size.
        let mut inspector = state.clone();
        inspector.set_viewport(80, 24);
        assert_eq!(
            inspector.handle_key(KeyCode::Enter),
            InboxEvent::OpenInspector
        );
        for (width, height) in sizes {
            inspector.set_viewport(width, height);
            let screen = rendered(&inspector, width, height);
            for value in &technical {
                assert!(
                    !screen.contains(value),
                    "{id} at {width}x{height}: inspector exposed {value}:\n{screen}"
                );
            }
            let compact = flat(&screen);
            for required in [
                task,
                project,
                provider,
                &item.reason,
                &item.action.label,
                &item.human_time,
            ]
            .into_iter()
            .chain(worker_name)
            {
                assert!(
                    compact.contains(required),
                    "{id} at {width}x{height}: missing {required:?}\n{screen}"
                );
            }
            let lines = screen.lines().collect::<Vec<_>>();
            let task_line = lines
                .iter()
                .position(|line| line.trim() == task)
                .unwrap_or_else(|| panic!("{id} at {width}x{height}: task line\n{screen}"));
            let owner_line = lines
                .iter()
                .position(|line| line.contains(project))
                .unwrap_or_else(|| panic!("{id} at {width}x{height}: owner line\n{screen}"));
            let reason_line = lines
                .iter()
                .position(|line| line.trim() == item.reason)
                .unwrap_or_else(|| panic!("{id} at {width}x{height}: reason line\n{screen}"));
            let action_line = lines
                .iter()
                .position(|line| line.contains("Next action") && line.contains(&item.action.label))
                .unwrap_or_else(|| panic!("{id} at {width}x{height}: action line\n{screen}"));
            let time_line = lines
                .iter()
                .position(|line| line.contains("Recorded") && line.contains(&item.human_time))
                .unwrap_or_else(|| panic!("{id} at {width}x{height}: time line\n{screen}"));
            assert!(
                task_line < owner_line
                    && owner_line < reason_line
                    && reason_line < action_line
                    && action_line < time_line,
                "{id} at {width}x{height}: lead order drifted:\n{screen}"
            );
            assert!(
                !screen.to_ascii_lowercase().contains("canary"),
                "{id} at {width}x{height}: canary leaked"
            );
        }
    }
}

#[test]
fn er06_fixture_reachability_two_actions_back_and_exact_action_scope() {
    let fixture = fixture_value();
    let cases = [
        (
            "same_title_three_sources",
            InboxActionKind::InspectRecordedFailure,
        ),
        ("worker_turn_reuse", InboxActionKind::InspectRecordedFailure),
        (
            "many_newer_non_failures",
            InboxActionKind::InspectRecordedFailure,
        ),
        (
            "fail_pass_later_edit",
            InboxActionKind::InspectReviewChronology,
        ),
        (
            "exact_same_revision_pass",
            InboxActionKind::InspectReviewChronology,
        ),
        (
            "completed_parent_failed_worker",
            InboxActionKind::InspectRecordedFailure,
        ),
        ("permission_denied", InboxActionKind::InspectRecordedFailure),
        ("metadata_only", InboxActionKind::InspectRecordedFailure),
        ("delayed_collector", InboxActionKind::InspectRecordedFailure),
        (
            "vanished_native_target",
            InboxActionKind::CopySafeResumeFallback,
        ),
        ("late_read_a_to_b", InboxActionKind::InspectReviewChronology),
    ];
    for (id, expected_action) in cases {
        let journey = fixture_journey(&fixture, id);
        let (reduction, catalog, routes) = fixture_reduction(journey);
        let mut state =
            InboxState::from_reduction(&reduction, &catalog, &routes, InboxAvailability::Ready);
        state.set_viewport(80, 24);
        let target = fixture_selected_id(&state, journey, None);
        assert_eq!(state.selected_id(), Some(&target), "{id}: target selection");
        let mut actions = 0u8;
        assert_eq!(state.handle_key(KeyCode::Enter), InboxEvent::OpenInspector);
        actions += 1;
        assert!(actions <= 2, "{id}: open inspector budget");
        let activation = match state.handle_key(KeyCode::Enter) {
            InboxEvent::Activate(request) => *request,
            other => panic!("{id}: expected activation, got {other:?}"),
        };
        actions += 1;
        assert!(actions <= 2, "{id}: action budget");
        assert_eq!(activation.action.kind, expected_action, "{id}");
        let owner = &journey["decision"]["selected_owner"];
        let scope = &activation.scope;
        assert_eq!(
            scope.source_id.as_str(),
            owner["source_id"].as_str().unwrap()
        );
        assert_eq!(scope.session_id.as_deref(), owner["session_id"].as_str());
        assert_eq!(scope.worker_id.as_deref(), owner["worker_id"].as_str());
        assert_eq!(scope.turn_id.as_deref(), owner["turn_id"].as_str());
        assert_eq!(
            activation.action.target.scope(),
            scope,
            "{id}: action target exact scope"
        );
        if expected_action == InboxActionKind::InspectRecordedFailure
            || expected_action == InboxActionKind::InspectReviewChronology
        {
            assert!(
                !activation.action.target.evidence().is_empty(),
                "{id}: action lacks exact evidence"
            );
        }
        assert_eq!(state.handle_key(KeyCode::Esc), InboxEvent::Back);
        assert_eq!(state.selected_id(), Some(&target), "{id}: Back origin");
        assert_eq!(state.view(), InboxView::Queue);
    }
}

#[test]
fn er06_permission_metadata_and_delayed_collection_attention_stay_distinct() {
    let fixture = fixture_value();
    for (id, expected_reason, expected_note) in [
        (
            "permission_denied",
            "permission denied",
            "existing content grant controls",
        ),
        ("metadata_only", "metadata-only", "metadata-only"),
        (
            "delayed_collector",
            "collector delayed",
            "explicit collection",
        ),
    ] {
        let journey = fixture_journey(&fixture, id);
        let (reduction, catalog, routes) = fixture_reduction(journey);
        let mut state =
            InboxState::from_reduction(&reduction, &catalog, &routes, InboxAvailability::Ready);
        state.set_viewport(80, 24);
        state.handle_key(KeyCode::Char('4'));
        assert_eq!(state.filter(), InboxFilter::CollectionAttention, "{id}");
        let item = state.selected_item().expect("collection candidate");
        assert_eq!(item.category, ExceptionCategory::CollectionAttention);
        assert_eq!(item.action.kind, InboxActionKind::OpenCollectionDiagnostics);
        assert!(
            item.reason.to_lowercase().contains(expected_reason),
            "{id}: reason {:?} lacks {expected_reason}",
            item.reason
        );
        let notes = item.notes.join(" ").to_lowercase();
        assert!(
            notes.contains(expected_note),
            "{id}: notes {:?} lack {expected_note}",
            item.notes
        );
        let action_label = item.action.label.clone();
        let screen = flat(&rendered(&state, 80, 24));
        let screen_lower = screen.to_lowercase();
        assert!(screen.contains("Capture"), "{id}: {screen}");
        assert!(screen_lower.contains(expected_reason), "{id}: {screen}");
        assert_eq!(state.handle_key(KeyCode::Enter), InboxEvent::OpenInspector);
        let inspector = flat(&rendered(&state, 80, 24));
        assert!(
            inspector.contains("Next action") && inspector.contains("Check capture status"),
            "{id}: {inspector}"
        );
        // No content grant field or auto-grant action exists in the presenter.
        assert!(
            !action_label.to_lowercase().contains("grant"),
            "{id}: action widens grants"
        );
    }
}

#[test]
fn fixture_technical_privacy_canary_and_negative_controls_hold() {
    let fixture = fixture_value();
    let journey = fixture_journey(&fixture, "same_title_three_sources");
    let (reduction, catalog, routes) = fixture_reduction(journey);
    let state = InboxState::from_reduction(&reduction, &catalog, &routes, InboxAvailability::Ready);
    let screen = rendered(&state, 80, 24);
    let decision = &journey["decision"];
    let values = fixture_technical_values(journey);
    for value in &values {
        assert!(!screen.contains(value), "{value} leaked:\n{screen}");
    }
    assert!(!screen.to_ascii_lowercase().contains("canary"));
    // Negative controls: a leaked canary or raw ID is rejected by the same
    // checks used for the ordinary view.
    let leaked_canary = format!("{screen} __PRIVACY_CANARY__");
    assert!(leaked_canary.to_ascii_lowercase().contains("canary"));
    let leaked_raw = format!(
        "{screen} {}",
        decision["technical_references"]["session_id"]
            .as_str()
            .unwrap()
    );
    assert!(
        leaked_raw.contains(
            decision["technical_references"]["session_id"]
                .as_str()
                .unwrap()
        )
    );
}

#[test]
fn back_restores_origin_scroll_filter_and_reference_toggle() {
    let mut summaries = Vec::new();
    let mut catalog_entries = Vec::new();
    let sessions = [
        "session-0",
        "session-1",
        "session-2",
        "session-3",
        "session-4",
        "session-5",
        "session-6",
        "session-7",
    ];
    for (index, session) in sessions.iter().enumerate() {
        let scope = scope("harness.fixture", session, None, Some("turn"));
        summaries.push(failed_check_summary(
            &scope,
            "test",
            &format!("check-{index}"),
            at(100 + index as u64),
        ));
        catalog_entries.push((
            "harness.fixture",
            *session,
            None,
            "Checkout review",
            Some("payments-web"),
            "Pi",
            None,
        ));
    }
    let reduction =
        agenturm_kernel::exception_candidates::reduce_exception_candidates(&summaries, &[], false);
    let catalog = simple_catalog(&catalog_entries);
    let mut state = InboxState::from_reduction(
        &reduction,
        &catalog,
        &InboxRouteLookup::default(),
        InboxAvailability::Ready,
    );
    state.set_viewport(60, 18);
    state.handle_key(KeyCode::Char('2'));
    assert_eq!(state.filter(), InboxFilter::ReadyForReview);
    for _ in 0..7 {
        state.handle_key(KeyCode::Down);
    }
    let origin_id = state.selected_id().cloned().expect("selected origin");
    let scroll = state.scroll();
    assert!(scroll > 0, "scroll did not advance: {scroll}");
    assert_eq!(state.handle_key(KeyCode::Char('#')), InboxEvent::None);
    assert!(state.show_references());
    let origin_scroll = state.scroll();
    assert_eq!(state.handle_key(KeyCode::Enter), InboxEvent::OpenInspector);
    let origin = state.origin().cloned().expect("origin");
    assert_eq!(origin.selected.as_ref(), Some(&origin_id));
    assert_eq!(origin.filter, InboxFilter::ReadyForReview);
    assert_eq!(origin.scroll, origin_scroll);
    assert!(origin.show_references);
    assert_eq!(origin.snapshot_id, Some(7.into()));
    state.handle_key(KeyCode::Home);
    assert_ne!(state.selected_id(), Some(&origin_id));
    state.handle_key(KeyCode::Char('#'));
    assert!(!state.show_references());
    assert_eq!(state.handle_key(KeyCode::Esc), InboxEvent::Back);
    assert_eq!(state.view(), InboxView::Queue);
    assert_eq!(state.selected_id(), Some(&origin_id));
    assert_eq!(state.filter(), InboxFilter::ReadyForReview);
    assert_eq!(state.scroll(), origin_scroll);
    assert!(state.show_references());
    let screen = rendered(&state, 60, 18);
    assert!(screen.contains("› "), "{screen}");
    assert!(screen.contains("Review"), "{screen}");
}

#[test]
fn theme_child_renders_all_categories_and_respects_monochrome() {
    let Ok(theme_name) = std::env::var(THEME_CHILD_ENV) else {
        return;
    };
    let _appearance = crate::theme::Picker::new();
    let mut state = four_category_state();
    state.set_viewport(120, 30);
    let terminal = render_terminal(&state, 120, 30);
    let buffer = terminal.backend().buffer();
    let text = (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    for needle in [
        "Working",
        "Needs you",
        "Review",
        "Capture",
        "Working newer",
        "Working older",
        "Read the request",
        "2026-12-30 09:00:50",
        "› ",
    ] {
        assert!(
            text.contains(needle),
            "theme {theme_name} lost {needle:?}:\n{text}"
        );
    }
    if theme_name == "monochrome" {
        assert!(!crate::colors(), "monochrome child still has colors");
        assert!(
            buffer
                .content()
                .iter()
                .all(|cell| cell.fg == Color::Reset && cell.bg == Color::Reset),
            "monochrome render painted a color"
        );
    }
    let mut compact = four_category_state();
    compact.set_viewport(80, 24);
    compact.handle_key(KeyCode::Char('2'));
    let compact_text = flat(&rendered(&compact, 80, 24));
    assert!(compact_text.contains("Checkout review"));
    assert!(compact_text.contains("Check failed"));
    assert_eq!(
        compact.handle_key(KeyCode::Enter),
        InboxEvent::OpenInspector
    );
    let detail_text = flat(&rendered(&compact, 80, 24));
    assert!(detail_text.contains("Inspect the failure"), "{detail_text}");
    assert!(detail_text.contains("2026-12-30 09:05:00"), "{detail_text}");
}

#[test]
fn application_themes_and_monochrome_keep_inbox_readable() {
    if std::env::var(THEME_CHILD_ENV).is_ok() {
        return;
    }
    let exe = std::env::current_exe().expect("current test binary");
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "agenturm-inbox-themes-{}-{stamp}",
        std::process::id()
    ));
    for name in ["Observation", "Current", "Bright", "Dark", "Solarized"] {
        let config_home = root.join(name);
        let directory = config_home.join("agenturm-rust");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("ui.json"),
            format!("{{\"theme\":\"{name}\"}}"),
        )
        .unwrap();
        let output = Command::new(&exe)
            .arg(
                "evidence_inbox::tests::theme_child_renders_all_categories_and_respects_monochrome",
            )
            .arg("--exact")
            .arg("--nocapture")
            .env(THEME_CHILD_ENV, name)
            .env("XDG_CONFIG_HOME", &config_home)
            .env("AGENTURM_UI_PREFERENCES", "1")
            .env_remove("NO_COLOR")
            .output()
            .expect("run theme child");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "theme {name} failed:\n{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let output = Command::new(&exe)
        .arg("evidence_inbox::tests::theme_child_renders_all_categories_and_respects_monochrome")
        .arg("--exact")
        .arg("--nocapture")
        .env(THEME_CHILD_ENV, "monochrome")
        .env("NO_COLOR", "1")
        .env("AGENTURM_UI_PREFERENCES", "1")
        .output()
        .expect("run monochrome child");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "monochrome failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let _ = std::fs::remove_dir_all(root);
}
