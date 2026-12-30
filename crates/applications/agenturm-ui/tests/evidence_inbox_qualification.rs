//! ER-12 integrated qualification for the public evidence-inbox API and
//! renderer at the required sizes in normal and monochrome modes.

use agenturm_kernel::ExtensionId;
use agenturm_kernel::ReadSnapshot;
use agenturm_kernel::evidence_contracts::{
    CaptureClass, CaptureClassCoverage, CaptureCoverage, CaptureReason, CaptureScope, CaptureState,
};
use agenturm_kernel::exception_candidates::{
    ExceptionCategory, ExceptionKind, ExceptionScope, reduce_exception_candidates,
};
use agenturm_kernel::work_summary::{
    ChangeEvidence, CheckFact, CheckResult, CoverageReason, CoverageState, EvidenceCoverage,
    FactRef, OutcomeState, OutcomeSummary, PendingRequestReason, PendingRequestSummary,
    ReportedChangeFact, ReportedChangesSummary, SourceSessionKey, SourceSessionSummary,
    SummaryValue, TurnWorkerKey, VerificationStatus, VerificationSummary,
    WORK_SUMMARY_CONTRACT_VERSION, WorkSummary, WorkSummaryScope,
};
use agenturm_ui::evidence_inbox::{
    InboxActionKind, InboxAvailability, InboxCatalog, InboxEvent, InboxFilter, InboxNativeReturn,
    InboxOwner, InboxRouteLookup, InboxState, InboxView, draw,
};
use crossterm::event::KeyCode;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::style::Color;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

const SOURCE: &str = "harness.fixture.er12";
const RAW_SOURCE: &str = "harness.fixture.er12";
const RAW_SESSION: &str = "session-er12-secret-9c1f";
const RAW_WORKER: &str = "worker-blue-secret-7a2b";
const RAW_TURN: &str = "turn-shared-secret-4d3e";
const RAW_PENDING_TURN: &str = "turn-pending-secret-8e4a";
const CANARY: &str = "fixture-payload-not-for-display";
const SNAPSHOT: u64 = 7;
const BASE_NS: u64 = 1_798_621_200_000_000_000;
const CHILD_ENV: &str = "AGENTURM_ER12_INBOX_CHILD";

fn at(seconds: u64) -> u64 {
    BASE_NS + seconds * 1_000_000_000
}

fn source_id() -> ExtensionId {
    ExtensionId::parse(SOURCE).unwrap()
}

fn scope(session: &str, worker: Option<&str>, turn: &str) -> ExceptionScope {
    ExceptionScope {
        source_id: source_id(),
        session_id: Some(session.into()),
        worker_id: worker.map(str::to_owned),
        turn_id: Some(turn.into()),
    }
}

fn fact(scope: &ExceptionScope, event: &str, operation: Option<&str>, observed: u64) -> FactRef {
    FactRef {
        source_id: scope.source_id.clone(),
        session_id: scope.session_id.clone(),
        worker_id: scope.worker_id.clone(),
        turn_id: scope.turn_id.clone(),
        operation_id: operation.map(str::to_owned),
        event_id: event.into(),
        revision: 0,
        observed_at_unix_ns: Some(observed),
        snapshot_id: Some(ReadSnapshot::from(SNAPSHOT)),
    }
}

fn base_summary(scope: &ExceptionScope, observed: u64) -> WorkSummary {
    WorkSummary {
        contract_version: WORK_SUMMARY_CONTRACT_VERSION,
        scope: WorkSummaryScope {
            source_session: SourceSessionKey {
                source_id: scope.source_id.clone(),
                session_id: scope.session_id.clone().unwrap_or_default(),
            },
            turn_worker: Some(TurnWorkerKey {
                worker_id: scope.worker_id.clone(),
                turn_id: scope.turn_id.clone(),
            }),
            snapshot_id: Some(SNAPSHOT.into()),
        },
        task: SummaryValue::Unknown,
        source_session: SourceSessionSummary {
            recorded_state: SummaryValue::Unknown,
            relationship: SummaryValue::Absent,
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
            snapshot_id: Some(SNAPSHOT.into()),
            reasons: Vec::new(),
        },
    }
}

fn fixture_state() -> InboxState {
    let running = scope("session-er12-running", None, "turn-running");
    let pending = scope(RAW_SESSION, None, RAW_PENDING_TURN);
    let stale = scope("session-er12-stale", None, "turn-stale");
    let worker_blue = scope("session-er12-workers", Some(RAW_WORKER), RAW_TURN);
    let worker_amber = scope("session-er12-workers", Some("worker-amber"), RAW_TURN);
    let partial = scope("session-er12-partial", None, "turn-partial");

    let mut running_summary = base_summary(&running, at(100));
    running_summary.outcome = SummaryValue::Known(OutcomeSummary {
        state: OutcomeState::Running,
        reason_code: None,
        fact: fact(&running, "run-running", None, at(100)),
    });
    let mut pending_summary = base_summary(&pending, at(150));
    pending_summary.pending_request = SummaryValue::Known(PendingRequestSummary {
        kind: None,
        reason: PendingRequestReason::Approval,
        seen: Some(false),
        fact: fact(&pending, "request-pending", None, at(150)),
    });
    let mut stale_summary = base_summary(&stale, at(300));
    stale_summary.outcome = SummaryValue::Known(OutcomeSummary {
        state: OutcomeState::Completed,
        reason_code: None,
        fact: fact(&stale, "complete-stale", None, at(300)),
    });
    stale_summary.verification = SummaryValue::Known(VerificationSummary {
        status: VerificationStatus::Stale,
        checks_total: SummaryValue::Known(2),
        failed_checks: SummaryValue::Known(1),
        checks: vec![
            CheckFact {
                category: "test".into(),
                result: CheckResult::Failed,
                fact: fact(&stale, "check-fail", Some("op-stale"), at(200)),
            },
            CheckFact {
                category: "test".into(),
                result: CheckResult::Passed,
                fact: fact(&stale, "check-pass", Some("op-stale"), at(240)),
            },
        ],
        checks_truncated: false,
    });
    let edit = fact(&stale, "edit-stale", Some("op-edit"), at(280));
    stale_summary.reported_changes = SummaryValue::Known(ReportedChangesSummary {
        records_total: SummaryValue::Known(1),
        added: SummaryValue::Unknown,
        updated: SummaryValue::Unknown,
        deleted: SummaryValue::Unknown,
        moved: SummaryValue::Unknown,
        reported_targets: SummaryValue::Known(1),
        records: vec![ReportedChangeFact {
            evidence: ChangeEvidence::ReportedTarget,
            added: SummaryValue::Unknown,
            updated: SummaryValue::Unknown,
            deleted: SummaryValue::Unknown,
            moved: SummaryValue::Unknown,
            files: SummaryValue::Unknown,
            fact: edit,
        }],
        records_truncated: false,
    });
    let mut blue = base_summary(&worker_blue, at(320));
    blue.outcome = SummaryValue::Known(OutcomeSummary {
        state: OutcomeState::Failed,
        reason_code: Some("synthetic_failure".into()),
        fact: fact(&worker_blue, "worker-blue-failed", None, at(320)),
    });
    let mut amber = base_summary(&worker_amber, at(330));
    amber.outcome = SummaryValue::Known(OutcomeSummary {
        state: OutcomeState::Completed,
        reason_code: None,
        fact: fact(&worker_amber, "worker-amber-complete", None, at(330)),
    });
    amber.verification = SummaryValue::Known(VerificationSummary {
        status: VerificationStatus::Passed,
        checks_total: SummaryValue::Known(1),
        failed_checks: SummaryValue::Known(0),
        checks: vec![CheckFact {
            category: "test".into(),
            result: CheckResult::Passed,
            fact: fact(
                &worker_amber,
                "worker-amber-pass",
                Some("op-amber"),
                at(325),
            ),
        }],
        checks_truncated: false,
    });
    let mut partial_summary = base_summary(&partial, at(400));
    partial_summary.evidence_coverage.state = CoverageState::Partial;
    partial_summary.evidence_coverage.page_truncated = true;
    partial_summary.evidence_coverage.reasons = vec![CoverageReason::CollectionLimitReached];

    let coverage = CaptureCoverage {
        scope: CaptureScope {
            source_id: source_id(),
            session_id: Some("session-er12-partial".into()),
            worker_id: None,
            turn_id: None,
            snapshot_id: Some(SNAPSHOT.into()),
        },
        state: CaptureState::Partial,
        evidence: EvidenceCoverage {
            state: CoverageState::Partial,
            page_truncated: true,
            collection_truncated: true,
            retained_observations: Some(12),
            receipt_sequence: Some(4),
            snapshot_id: Some(SNAPSHOT.into()),
            reasons: vec![
                CoverageReason::EarlierObservationsOmitted,
                CoverageReason::CollectionLimitReached,
            ],
        },
        classes: vec![
            CaptureClassCoverage {
                class: CaptureClass::Checks,
                state: CaptureState::Captured,
                observed: SummaryValue::Known(2),
                expected: SummaryValue::Known(3),
                reasons: Vec::new(),
            },
            CaptureClassCoverage {
                class: CaptureClass::Commands,
                state: CaptureState::Unsupported,
                observed: SummaryValue::NotApplicable,
                expected: SummaryValue::NotApplicable,
                reasons: vec![CaptureReason::UnsupportedBySource],
            },
        ],
        classes_truncated: false,
        reasons: vec![CaptureReason::CollectorDelayed],
    };
    let summaries = vec![
        running_summary,
        pending_summary,
        stale_summary,
        blue,
        amber,
        partial_summary,
    ];
    let reduction = reduce_exception_candidates(&summaries, &[coverage], false);

    let mut catalog = InboxCatalog::default();
    catalog.insert_source(SOURCE, "Pi");
    catalog.insert_owner(
        SOURCE,
        "session-er12-running",
        None,
        InboxOwner::new("Running task", Some("payments-web"), "Pi", None),
    );
    catalog.insert_owner(
        SOURCE,
        RAW_SESSION,
        None,
        InboxOwner::new("Checkout review", Some("payments-web"), "Pi", None),
    );
    catalog.insert_owner(
        SOURCE,
        "session-er12-stale",
        None,
        InboxOwner::new("Stale review", Some("payments-api"), "Pi", None),
    );
    catalog.insert_owner(
        SOURCE,
        "session-er12-workers",
        Some(RAW_WORKER),
        InboxOwner::new(
            "Worker task",
            Some("payments-api"),
            "Pi",
            Some("Blue worker"),
        ),
    );
    catalog.insert_owner(
        SOURCE,
        "session-er12-workers",
        Some("worker-amber"),
        InboxOwner::new(
            "Worker task",
            Some("payments-api"),
            "Pi",
            Some("Amber worker"),
        ),
    );

    let mut routes = InboxRouteLookup::default();
    routes.insert(
        SOURCE,
        "session-er12-running",
        None,
        InboxNativeReturn::VerifiedLiveTarget,
    );
    routes.insert(
        SOURCE,
        RAW_SESSION,
        None,
        InboxNativeReturn::StaleEvidence {
            target_vanished: true,
            copy_fallback: true,
        },
    );
    routes.insert(
        SOURCE,
        "session-er12-workers",
        Some(RAW_WORKER),
        InboxNativeReturn::VerifiedLiveTarget,
    );
    InboxState::from_reduction(&reduction, &catalog, &routes, InboxAvailability::Ready)
}

fn item_id(
    state: &InboxState,
    kind: ExceptionKind,
) -> agenturm_kernel::exception_candidates::ExceptionCandidateId {
    state
        .queue()
        .items()
        .find(|item| item.kind == kind)
        .map(|item| item.id.clone())
        .unwrap_or_else(|| panic!("missing inbox item of kind {kind:?}"))
}

fn rendered(state: &InboxState, width: u16, height: u16) -> (String, Terminal<TestBackend>) {
    let mut view = state.clone();
    view.set_viewport(width, height);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| draw(frame, &view)).unwrap();
    let buffer = terminal.backend().buffer();
    let text = (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    (text, terminal)
}

fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn queue_categories_routes_late_responses_and_private_references_stay_truthful() {
    let mut state = fixture_state();
    let counts = state.queue().counts();
    assert!(counts.working >= 1);
    assert!(counts.needs_response >= 1);
    assert!(counts.ready_for_review >= 2);
    assert!(counts.collection_attention >= 1);
    assert_eq!(
        state.selected_item().map(|item| item.category),
        Some(ExceptionCategory::NeedsResponse),
        "a blocking request leads the review queue"
    );

    let running_id = item_id(&state, ExceptionKind::AgentRunning);
    assert!(state.select_id(&running_id));
    let running = state.selected_item().unwrap().clone();
    assert_eq!(running.action.kind, InboxActionKind::VerifiedNativeReturn);
    assert!(running.action.kind.is_verified_native_return());
    assert!(!running.action.copy_only);
    assert!(running.action.recheck_before_handoff);

    let pending_id = item_id(&state, ExceptionKind::PendingRequest);
    assert!(state.select_id(&pending_id));
    let pending = state.selected_item().unwrap().clone();
    assert_eq!(pending.action.kind, InboxActionKind::CopySafeResumeFallback);
    assert!(pending.action.copy_only);
    assert!(pending.action.label.contains("Copy resume command"));
    assert!(pending.native_return.allows_copy_fallback());
    assert!(!pending.native_return.offers_verified_live_target());
    assert!(
        pending
            .native_return
            .limitation_note()
            .is_some_and(|note| note.contains("vanished"))
    );

    // Two workers reuse one turn ID; the failed worker remains exact and never
    // receives a live terminal route.
    let failed_worker = state
        .queue()
        .items()
        .find(|item| {
            item.kind == ExceptionKind::AgentFailed
                && item.scope.worker_id.as_deref() == Some(RAW_WORKER)
        })
        .cloned()
        .expect("failed worker item");
    assert_eq!(failed_worker.scope.worker_id.as_deref(), Some(RAW_WORKER));
    let passing_worker = state
        .queue()
        .items()
        .find(|item| {
            item.kind == ExceptionKind::AgentCompleted
                && item.scope.worker_id.as_deref() == Some("worker-amber")
        })
        .cloned()
        .expect("passing sibling worker item");
    assert_ne!(failed_worker.id, passing_worker.id);
    assert!(state.select_id(&failed_worker.id));
    let worker_item = state.selected_item().unwrap().clone();
    assert_eq!(
        worker_item.native_return,
        InboxNativeReturn::UnsupportedWorker
    );
    assert_ne!(
        worker_item.action.kind,
        InboxActionKind::VerifiedNativeReturn
    );
    assert!(!worker_item.action.label.contains("Raw"));

    // A late detail response for the previous selection is rejected and never
    // appears under the new owner.
    assert!(state.select_id(&running_id));
    let request = state.begin_detail_refresh().expect("detail request");
    assert!(state.select_id(&pending_id));
    let stale_response = agenturm_ui::evidence_inbox::InboxDetailResponse {
        candidate_id: request.candidate_id.clone(),
        scope: request.scope.clone(),
        snapshot_id: request.snapshot_id,
        native_return: Some(InboxNativeReturn::VerifiedLiveTarget),
    };
    assert!(
        state
            .accept_detail_response(&request, &stale_response)
            .is_err()
    );
    assert_eq!(state.selected_id(), Some(&pending_id));
    assert!(state.notice().is_some());
    assert_eq!(state.handle_key(KeyCode::Esc), InboxEvent::Exit);

    // Back restores the exact origin selection, filter, scroll and reference toggle.
    let mut navigation = fixture_state();
    navigation.set_viewport(60, 18);
    assert_eq!(navigation.handle_key(KeyCode::Char('2')), InboxEvent::None);
    assert_eq!(navigation.filter(), InboxFilter::ReadyForReview);
    let origin_id = navigation.selected_id().cloned().expect("origin selection");
    assert_eq!(navigation.handle_key(KeyCode::Char('#')), InboxEvent::None);
    assert!(navigation.show_references());
    let scroll = navigation.scroll();
    assert_eq!(
        navigation.handle_key(KeyCode::Enter),
        InboxEvent::OpenInspector
    );
    assert_eq!(navigation.view(), InboxView::Inspector);
    let origin = navigation.origin().cloned().expect("saved origin");
    assert_eq!(origin.selected.as_ref(), Some(&origin_id));
    assert_eq!(origin.filter, InboxFilter::ReadyForReview);
    assert_eq!(origin.scroll, scroll);
    assert!(origin.show_references);
    assert_eq!(navigation.handle_key(KeyCode::Esc), InboxEvent::Back);
    assert_eq!(navigation.view(), InboxView::Queue);
    assert_eq!(navigation.selected_id(), Some(&origin_id));
    assert_eq!(navigation.filter(), InboxFilter::ReadyForReview);
    assert!(navigation.show_references());
}

#[test]
fn ordinary_view_keeps_technical_references_and_canary_out_of_the_queue() {
    let mut state = fixture_state();
    state.set_viewport(80, 24);
    let pending_id = item_id(&state, ExceptionKind::PendingRequest);
    assert!(state.select_id(&pending_id));

    for (width, height) in [(60, 18), (80, 24), (120, 30)] {
        let (text, _) = rendered(&state, width, height);
        let normal = flat(&text);
        assert!(
            normal.contains("Checkout review"),
            "{width}x{height}: {text}"
        );
        assert!(normal.contains("Pi"), "{width}x{height}: {text}");
        assert!(
            normal.contains("Waiting for approval"),
            "{width}x{height}: {text}"
        );
        let item = state.selected_item().unwrap();
        if width >= 110 {
            assert!(
                normal.contains("Copy resume command"),
                "{width}x{height}: {text}"
            );
            assert!(
                normal.contains(&item.human_time),
                "{width}x{height}: {text}"
            );
        }
        for raw in [
            RAW_SOURCE,
            RAW_SESSION,
            RAW_WORKER,
            RAW_TURN,
            RAW_PENDING_TURN,
        ] {
            assert!(
                !text.contains(raw),
                "{width}x{height}: raw reference {raw} leaked\n{text}"
            );
        }
        assert!(!text.to_ascii_lowercase().contains("canary"));
        assert!(!text.contains(CANARY));
    }

    // Technical references appear only after the explicit toggle and in the inspector.
    let mut inspector = state.clone();
    inspector.set_viewport(80, 24);
    assert_eq!(
        inspector.handle_key(KeyCode::Enter),
        InboxEvent::OpenInspector
    );
    for (width, height) in [(60, 18), (80, 24), (120, 30)] {
        inspector.set_viewport(width, height);
        let (before, _) = rendered(&inspector, width, height);
        assert!(
            before.contains("# show notes and references"),
            "{width}x{height}: {before}"
        );
        assert!(
            before.contains("Next action") && before.contains("Copy resume command"),
            "{width}x{height}: {before}"
        );
        assert!(
            before.contains(&state.selected_item().unwrap().human_time),
            "{width}x{height}: {before}"
        );
    }
    let mut with_refs = inspector.clone();
    assert_eq!(with_refs.handle_key(KeyCode::Char('#')), InboxEvent::None);
    assert!(with_refs.show_references());
    let (after, _) = rendered(&with_refs, 80, 24);
    assert!(after.contains("References"));
    assert!(after.contains(RAW_SESSION));
    assert!(after.contains(RAW_PENDING_TURN));
    assert!(!after.contains(CANARY));
}

#[test]
fn render_child_mode() {
    let Ok(mode) = std::env::var(CHILD_ENV) else {
        return;
    };
    let mut state = fixture_state();
    let pending_id = item_id(&state, ExceptionKind::PendingRequest);
    assert!(state.select_id(&pending_id));
    for (width, height) in [(60, 18), (80, 24), (120, 30)] {
        let (text, terminal) = rendered(&state, width, height);
        let normal = flat(&text);
        assert!(normal.contains("Review"), "{width}x{height}: {text}");
        assert!(
            normal.contains("Waiting for approval"),
            "{width}x{height}: {text}"
        );
        assert!(!text.contains(RAW_SOURCE));
        assert!(!text.contains(RAW_SESSION));
        assert!(!text.contains(RAW_WORKER));
        assert!(!text.contains(RAW_TURN));
        assert!(!text.contains(RAW_PENDING_TURN));
        assert!(!text.contains(CANARY));
        let buffer = terminal.backend().buffer();
        let colored = buffer
            .content()
            .iter()
            .any(|cell| cell.fg != Color::Reset || cell.bg != Color::Reset);
        if mode == "monochrome" {
            assert!(
                !colored,
                "monochrome render at {width}x{height} painted a color"
            );
        } else {
            assert!(
                colored,
                "normal render at {width}x{height} lost palette colors"
            );
        }
    }
}

#[test]
fn renders_at_required_sizes_in_normal_and_monochrome_modes() {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let executable = std::env::current_exe().expect("current test executable");
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    let scratch = std::env::temp_dir().join(format!(
        "agenturm-er12-inbox-mode-{}-{sequence}",
        std::process::id()
    ));
    std::fs::create_dir_all(&scratch).unwrap();
    for mode in ["normal", "monochrome"] {
        let mut command = Command::new(&executable);
        command
            .arg("--exact")
            .arg("render_child_mode")
            .arg("--nocapture")
            .env(CHILD_ENV, mode)
            .env("XDG_CONFIG_HOME", &scratch)
            .env("AGENTURM_UI_PREFERENCES", "0");
        if mode == "monochrome" {
            command.env("NO_COLOR", "1");
        } else {
            command.env_remove("NO_COLOR");
        }
        let output = command.output().expect("run inbox render child");
        assert!(
            output.status.success(),
            "inbox {mode} child failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "inbox {mode} child did not run a test:\n{}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
    let _ = std::fs::remove_dir_all(scratch);
}
