//! G03 selected-task sidebar contract tests.
//!
//! These tests drive the real Workspace and command center renderer with
//! synthetic records so they establish the red state before the sidebar
//! prioritization changes land.

use super::tests::{catalog, pending_request, press, session, session_history_page};
use super::*;
use agenturm_kernel::native_review::NativeRequestKind;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use std::time::{SystemTime, UNIX_EPOCH};
use unicode_width::UnicodeWidthStr;

const FIVE_MINUTES_NS: u64 = 5 * 60 * 1_000_000_000;

fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos() as u64
}

fn task(id: &str, title: &str, state: &str, project: &str) -> RecordedSession {
    let mut row = session("harness.codex", id, state, None);
    row.task_title = Some(title.into());
    row.project_path = Some(project.into());
    row.project_origin = Some(ProjectOrigin::NativeRecordedWorkspace);
    row.updated_at_unix_ns = now_ns().saturating_sub(FIVE_MINUTES_NS);
    row
}

fn context(last_activity: Option<&str>, permission: Option<&str>) -> NativeSessionContext {
    NativeSessionContext {
        recent_permission: permission.map(Box::<str>::from),
        last_activity: last_activity.map(Box::<str>::from),
        ..NativeSessionContext::default()
    }
}

fn render_buffer(workspace: &mut Workspace, width: u16, height: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test terminal");
    terminal
        .draw(|frame| draw_workspace(frame, workspace))
        .expect("draw workspace");
    terminal.backend().buffer().clone()
}

fn glyph_lines(buffer: &Buffer) -> Vec<String> {
    (buffer.area.top()..buffer.area.bottom())
        .map(|y| {
            let mut line = String::new();
            let mut x = buffer.area.left();
            while x < buffer.area.right() {
                let symbol = buffer[(x, y)].symbol();
                line.push_str(symbol);
                x += symbol.cell_width().max(1);
            }
            line
        })
        .collect()
}

/// The selected-task pane is everything to the right of the master/detail seam.
fn detail_pane(buffer: &Buffer) -> String {
    glyph_lines(buffer)
        .into_iter()
        .filter_map(|line| line.split_once('│').map(|(_, right)| right.to_owned()))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn v2_g03_missing() {
    for missing in [None, Some(""), Some("   ")] {
        let mut row = task(
            "missing-permission",
            "Synthetic task without a decision",
            "running",
            "/synthetic/v2-g03/missing",
        );
        row.native_context = Some(Box::new(context(
            Some("Synthetic latest meaningful action"),
            missing,
        )));
        let mut workspace = Workspace::new();
        workspace.agents.update(catalog(vec![row]));
        let buffer = render_buffer(&mut workspace, 160, 32);
        let detail = detail_pane(&buffer);
        assert!(
            detail.contains("Synthetic latest meaningful action"),
            "the meaningful action stays visible: {detail:?}"
        );
        assert!(
            !detail.contains("Recorded permissions"),
            "no empty permission heading for {missing:?}: {detail:?}"
        );
        assert!(
            !detail.contains("No decision"),
            "no no-decision filler for {missing:?}: {detail:?}"
        );
        assert!(
            !detail.contains("recent evidence"),
            "no empty-evidence placeholder for {missing:?}: {detail:?}"
        );
    }

    // Positive control: a genuinely recorded decision still renders.
    let mut recorded = task(
        "recorded-permission",
        "Synthetic task with a recorded decision",
        "running",
        "/synthetic/v2-g03/missing",
    );
    recorded.native_context = Some(Box::new(context(
        Some("Synthetic latest meaningful action"),
        Some("Synthetic permission decision"),
    )));
    let mut workspace = Workspace::new();
    workspace.agents.update(catalog(vec![recorded]));
    let detail = detail_pane(&render_buffer(&mut workspace, 160, 32));
    assert!(
        detail.contains("Recorded permissions"),
        "a real recorded permission keeps its heading: {detail:?}"
    );
    assert!(
        detail.contains("Synthetic permission decision"),
        "a real recorded permission keeps its value: {detail:?}"
    );
    assert!(!detail.contains("No decision"), "{detail:?}");
}

#[test]
fn v2_g03_pending() {
    let mut row = task(
        "pending-request",
        "Synthetic pending approval task",
        "paused",
        "/synthetic/v2-g03/pending",
    );
    row.native_context = Some(Box::new(context(
        Some("Synthetic unrelated activity marker"),
        None,
    )));
    let mut request = pending_request(&row);
    request.kind = Some(NativeRequestKind::Approval);
    request.reason = "codex_approval_request".into();
    request.command = Some("cargo test --locked synthetic".into());
    request.timestamp = row.updated_at_unix_ns;
    row.pending_requests.push(request);

    let mut workspace = Workspace::new();
    workspace.agents.update(catalog(vec![row.clone()]));
    let detail = detail_pane(&render_buffer(&mut workspace, 160, 40));
    let reason_at = detail
        .find("Approval requested")
        .unwrap_or_else(|| panic!("pending human reason missing: {detail:?}"));
    let activity_at = detail
        .find("Synthetic unrelated activity marker")
        .unwrap_or_else(|| panic!("latest activity missing: {detail:?}"));
    assert!(
        reason_at < activity_at,
        "pending request reason precedes activity: {detail:?}"
    );
    assert!(
        detail.contains("Next"),
        "selected task offers one next action: {detail:?}"
    );
    assert!(
        detail.contains("Approve cargo test --locked synthetic"),
        "approval next action names the recorded command: {detail:?}"
    );

    // Negative control: once the request is gone, no request reason is claimed.
    let mut resolved = row;
    resolved.pending_requests.clear();
    let mut workspace = Workspace::new();
    workspace.agents.update(catalog(vec![resolved]));
    let detail = detail_pane(&render_buffer(&mut workspace, 160, 40));
    assert!(!detail.contains("Approval requested"), "{detail:?}");
    assert!(!detail.contains("Approve cargo test"), "{detail:?}");
}

#[test]
fn v2_g03_failure() {
    let mut failed = task(
        "failed-verification",
        "Synthetic failed verification task",
        "failed",
        "/synthetic/v2-g03/failure",
    );
    failed.reason = Some("codex_network_error".into());
    failed.native_context = Some(Box::new(context(
        Some("Unrelated activity after failure marker"),
        None,
    )));
    let mut workspace = Workspace::new();
    workspace.agents.update(catalog(vec![failed.clone()]));
    let detail = detail_pane(&render_buffer(&mut workspace, 160, 32));
    let failure_at = detail
        .find("Run failed · Network error")
        .unwrap_or_else(|| panic!("classified failure missing: {detail:?}"));
    let activity_at = detail
        .find("Unrelated activity after failure marker")
        .unwrap_or_else(|| panic!("activity missing: {detail:?}"));
    assert!(
        failure_at < activity_at,
        "failure is prioritized over unrelated activity: {detail:?}"
    );
    assert!(
        detail.contains("Inspect failure evidence"),
        "failure advertises direct evidence navigation: {detail:?}"
    );

    // One action opens matching evidence for the exact selected failure.
    let (sender, requests) = mpsc::channel();
    assert!(!press(&mut workspace, &sender, KeyCode::Char('s')));
    match requests.try_recv().expect("evidence request") {
        WorkspaceRequest::History {
            selection: HistorySelection::Session(opened, SessionView::Activity),
            ..
        } => assert_eq!(
            session_key(&opened),
            session_key(&failed),
            "evidence belongs to the selected failure"
        ),
        _ => panic!("s must open the selected failure's evidence in one action"),
    }

    // Negative control: healthy completed work does not advertise failure evidence.
    let mut healthy = task(
        "healthy-verification",
        "Synthetic healthy verification task",
        "completed",
        "/synthetic/v2-g03/failure",
    );
    healthy.native_context = Some(Box::new(context(Some("Completed checks marker"), None)));
    let mut workspace = Workspace::new();
    workspace.agents.update(catalog(vec![healthy]));
    let detail = detail_pane(&render_buffer(&mut workspace, 160, 32));
    assert!(!detail.contains("Inspect failure evidence"), "{detail:?}");
    assert!(!detail.contains("Run failed"), "{detail:?}");
}

#[test]
fn v2_g03_age() {
    // A pending request must not repeat a timestamp: one recorded age only.
    let mut pending = task(
        "age-pending",
        "Synthetic age check task",
        "running",
        "/synthetic/v2-g03/age-check",
    );
    pending.native_context = Some(Box::new(context(Some("Latest synthetic activity"), None)));
    let mut request = pending_request(&pending);
    request.kind = Some(NativeRequestKind::Approval);
    request.reason = "codex_approval_request".into();
    request.command = Some("cargo test --locked synthetic".into());
    request.timestamp = pending.updated_at_unix_ns;
    pending.pending_requests.push(request);
    let mut workspace = Workspace::new();
    workspace.agents.update(catalog(vec![pending]));
    let detail = detail_pane(&render_buffer(&mut workspace, 160, 40));
    assert_eq!(
        detail.matches("ago").count(),
        1,
        "the selected task shows exactly one timestamp: {detail:?}"
    );

    // Unknown recorded lifecycle values do not become invented status labels.
    let mut unknown = task(
        "age-unknown",
        "Synthetic age check task",
        "unrecognized",
        "/synthetic/v2-g03/age-check",
    );
    unknown.native_context = Some(Box::new(context(Some("Latest synthetic activity"), None)));
    let mut workspace = Workspace::new();
    workspace.agents.update(catalog(vec![unknown]));
    let detail = detail_pane(&render_buffer(&mut workspace, 160, 32));
    assert_eq!(
        detail.matches("ago").count(),
        1,
        "the unknown-state task shows one timestamp: {detail:?}"
    );
    for invented in [
        "Unknown",
        "Ready",
        "Working",
        "Failed",
        "Completed",
        "Interrupted",
        "Paused",
        "Approval",
        "Blocked",
        "Waiting",
    ] {
        assert!(
            !detail.contains(invented),
            "invented status {invented:?} is absent: {detail:?}"
        );
    }

    // Positive control: a known classification is still rendered.
    let mut completed = task(
        "age-completed",
        "Synthetic age check task",
        "completed",
        "/synthetic/v2-g03/age-check",
    );
    completed.native_context = Some(Box::new(context(Some("Latest synthetic activity"), None)));
    let mut workspace = Workspace::new();
    workspace.agents.update(catalog(vec![completed]));
    let detail = detail_pane(&render_buffer(&mut workspace, 160, 32));
    assert!(detail.contains("Ready"), "{detail:?}");
    assert_eq!(detail.matches("ago").count(), 1, "{detail:?}");
}

#[test]
fn v2_g03_small() {
    let mut selected = task(
        "small-selected",
        "Synthetic compact task with a long descriptive title",
        "running",
        "/synthetic/v2-g03/small",
    );
    selected.home_evidence.observed = Some(Box::new(crate::outcome::ObservedOutcome {
        changes: vec![format!(
            "{} synthetic-tail-token",
            "long-detail ".repeat(40)
        )],
        checks: Vec::new(),
        git: Vec::new(),
        failures: Vec::new(),
    }));
    let mut workspace = Workspace::new();
    workspace.agents.update(catalog(vec![selected.clone()]));
    let buffer = render_buffer(&mut workspace, 80, 24);
    let screen = glyph_lines(&buffer).join("\n");
    assert!(
        !screen.contains("Selected task"),
        "80x24 keeps the compact list explicit instead of a cramped sidebar:\n{screen}"
    );
    let selected_line = glyph_lines(&buffer)
        .into_iter()
        .find(|line| line.contains("Synthetic compact task"))
        .expect("selected compact task");
    assert!(
        selected_line.contains('›'),
        "compact selection stays explicit: {selected_line}"
    );

    // Enter reaches full-width detail for the exact selected task in one action.
    let (sender, requests) = mpsc::channel();
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    match requests.try_recv().expect("inspect request") {
        WorkspaceRequest::History {
            selection: HistorySelection::Session(opened, SessionView::Overview),
            ..
        } => assert_eq!(
            session_key(&opened),
            session_key(&selected),
            "full-width detail opens the selected task"
        ),
        _ => panic!("Enter must reach full-width detail"),
    }
    let page = session_history_page(&["Session overview"]);
    workspace.finish(Ok(WorkspaceResponse::History(page)));

    let buffer = render_buffer(&mut workspace, 80, 24);
    let detail = glyph_lines(&buffer).join("\n");
    assert!(
        detail.contains("Overview") && detail.contains("Observed work"),
        "full-width Review is reachable at 80x24:\n{detail}"
    );
    assert!(
        detail.contains("synthetic-tail-token"),
        "long detail wraps into view without horizontal scrolling:\n{detail}"
    );
    for line in glyph_lines(&buffer) {
        assert!(
            line.width() <= 80,
            "detail content never exceeds the 80-column viewport: {line:?}"
        );
    }
}

#[test]
fn v2_g03_unicode() {
    let mut failed = task(
        "wide-failed",
        "TASK-FAILED 修复重试 👩‍💻 每周发布验证以及很长的任务标题用于检查列宽是否保持稳定",
        "failed",
        "/synthetic/v2-g03/文档/修复/very-long-wide-project-name",
    );
    failed.provider_display_name = Some("修复团队".into());
    failed.reason = Some("codex_network_error".into());
    failed.native_context = Some(Box::new(context(
        Some("检查失败: cargo test 修复 👩‍💻 synthetic-tail"),
        None,
    )));
    let mut ready = task(
        "wide-ready",
        "TASK-READY Résumé 修复 👩‍💻 每周发布验证以及很长的任务标题用于检查列宽是否保持稳定",
        "completed",
        "/synthetic/v2-g03/文档/发布",
    );
    ready.provider_display_name = Some("修复团队".into());
    ready.native_context = Some(Box::new(context(
        Some("检查通过: cargo test 修复 👩‍💻"),
        None,
    )));
    ready.updated_at_unix_ns = failed.updated_at_unix_ns.saturating_sub(60_000_000_000);

    let mut workspace = Workspace::new();
    workspace.agents.update(catalog(vec![failed, ready]));
    let failed_position = workspace
        .agents
        .visible
        .iter()
        .position(|item| {
            workspace
                .agents
                .catalog
                .as_ref()
                .expect("visible rows have a catalog")
                .sessions[item.index]
                .session_id
                == "wide-failed"
        })
        .expect("failed task is selectable");
    workspace.agents.selection.select(Some(failed_position));
    for (width, height) in [(80, 24), (120, 32), (160, 40)] {
        let buffer = render_buffer(&mut workspace, width, height);
        let rows = glyph_lines(&buffer);
        let header = rows
            .iter()
            .find(|line| line.contains("Last state"))
            .unwrap_or_else(|| panic!("{width}x{height}: missing state header: {rows:?}"));
        let state_x = header
            .split_once("Last state")
            .map(|(left, _)| left.width())
            .expect("state header prefix");
        for (marker, expected_state) in [("TASK-FAILED", "× Failed"), ("TASK-READY", "◇ Ready")]
        {
            let y = rows
                .iter()
                .position(|line| {
                    line.split_once('│')
                        .map_or(line.as_str(), |(left, _)| left)
                        .contains(marker)
                })
                .unwrap_or_else(|| panic!("{width}x{height}: missing {marker}: {rows:?}"))
                as u16;
            let state: String = (state_x..state_x + 11)
                .map(|x| buffer[(x as u16, y)].symbol())
                .collect();
            assert_eq!(
                state.trim(),
                expected_state,
                "{width}x{height}: wide characters must not shift the state column: {rows:?}"
            );
            if width < 120 {
                assert!(
                    rows[usize::from(y)].contains('…'),
                    "{width}x{height}: a clipped wide title keeps the display-cell ellipsis"
                );
            }
        }
        if width >= 120 {
            let detail = detail_pane(&buffer);
            assert!(detail.contains("Next"), "{width}x{height}: {detail:?}");
            assert!(
                detail.contains("Inspect failure evidence"),
                "{width}x{height}: {detail:?}"
            );
            assert!(
                detail.contains("检查失败"),
                "{width}x{height}: wide activity remains intact: {detail:?}"
            );
        }
    }
}
