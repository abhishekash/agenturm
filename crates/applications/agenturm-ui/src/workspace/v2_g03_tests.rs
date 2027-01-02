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

fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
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
            detail.contains("OBSERVED WORK") && detail.contains("Activity"),
            "Review structure stays visible: {detail:?}"
        );
        assert!(
            detail.contains("Synthetic latest meaningful action"),
            "the meaningful action stays visible: {detail:?}"
        );
        assert!(
            !detail.contains("Recorded permissions"),
            "Review does not invent a permission heading for {missing:?}: {detail:?}"
        );
        assert!(
            !detail.contains("No decision"),
            "no no-decision filler: {detail:?}"
        );
        assert!(
            !detail.contains("recent evidence"),
            "no empty-evidence placeholder: {detail:?}"
        );
    }

    // Positive control: a genuinely recorded permission stays recorded and
    // reachable through the exact Permissions inspector, without adding a
    // synthetic section to Review.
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
    let expected_session = recorded.clone();
    let mut workspace = Workspace::new();
    workspace.agents.update(catalog(vec![recorded]));
    let detail = detail_pane(&render_buffer(&mut workspace, 160, 32));
    assert!(
        detail.contains("Synthetic latest meaningful action"),
        "{detail:?}"
    );
    assert!(!detail.contains("Recorded permissions"), "{detail:?}");
    assert!(!detail.contains("No decision"), "{detail:?}");
    assert_eq!(
        expected_session
            .native_context
            .as_deref()
            .and_then(|context| context.recent_permission.as_deref()),
        Some("Synthetic permission decision")
    );
    let (sender, requests) = mpsc::channel();
    assert!(!press(&mut workspace, &sender, KeyCode::Char('M')));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::History {
            selection: HistorySelection::Session(found, SessionView::Permissions),
            ..
        }) if session_key(&found) == session_key(&expected_session)
    ));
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
    let buffer = render_buffer(&mut workspace, 160, 40);
    let rows = glyph_lines(&buffer);
    let detail = detail_pane(&buffer);
    let detail_flat = flat(&detail);
    assert!(detail.contains("OBSERVED WORK"), "{detail:?}");
    assert!(
        detail_flat.contains("Synthetic unrelated activity marker"),
        "{detail:?}"
    );
    assert!(detail.contains("NEEDS ATTENTION"), "{detail:?}");
    assert!(
        detail_flat.contains("Waiting for approval · cargo test --locked synthetic"),
        "pending approval names its recorded command: {detail:?}"
    );
    assert!(
        detail_flat.contains("Next")
            && detail_flat.contains("Approve or deny the request in the agent terminal"),
        "approval offers its next action: {detail:?}"
    );
    let list_side = rows
        .iter()
        .map(|line| line.split_once('│').map_or(line.as_str(), |(left, _)| left))
        .collect::<Vec<_>>()
        .join("\n");
    let title_y = rows
        .iter()
        .position(|line| line.contains("Synthetic pending approval task"))
        .expect("selected row");
    let row_summary = rows
        .get(title_y + 1)
        .map(|line| line.split_once('│').map_or(line.as_str(), |(left, _)| left))
        .unwrap_or("");
    let row_summary_flat = flat(row_summary);
    assert!(
        row_summary_flat.contains("Waiting for approval")
            && row_summary_flat.contains("cargo test --locked synthetic"),
        "row preview prioritizes the blocker: {rows:?}"
    );
    assert!(
        !row_summary.contains("Synthetic unrelated activity marker"),
        "activity does not displace the blocker: {rows:?}"
    );
    assert!(list_side.contains("NEEDS ATTENTION"), "{rows:?}");

    // Negative control: once the request is gone, no approval reason or
    // command is claimed.
    let mut resolved = row;
    resolved.pending_requests.clear();
    let mut workspace = Workspace::new();
    workspace.agents.update(catalog(vec![resolved]));
    let detail = detail_pane(&render_buffer(&mut workspace, 160, 40));
    assert!(!detail.contains("Waiting for approval"), "{detail:?}");
    assert!(!detail.contains("Approve or deny"), "{detail:?}");
    assert!(
        !detail.contains("cargo test --locked synthetic"),
        "{detail:?}"
    );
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
    let buffer = render_buffer(&mut workspace, 160, 32);
    let rows = glyph_lines(&buffer);
    let detail = detail_pane(&buffer);
    let detail_flat = flat(&detail);
    assert_eq!(
        detail_flat
            .matches("Unrelated activity after failure marker")
            .count(),
        1,
        "activity is retained once: {detail:?}"
    );
    assert!(detail.contains("OBSERVED WORK"), "{detail:?}");
    assert!(detail.contains("NEEDS ATTENTION"), "{detail:?}");
    assert!(
        detail_flat.contains("Failed: Network Error"),
        "humanized failure cause is advertised: {detail:?}"
    );
    assert!(
        detail_flat.contains("Next") && detail_flat.contains("Inspect the failed turn's evidence"),
        "failure advertises direct evidence navigation: {detail:?}"
    );
    // The Agents row preview prioritizes the failure over unrelated activity.
    let title_y = rows
        .iter()
        .position(|line| line.contains("Synthetic failed verification task"))
        .expect("selected failed row");
    let row_summary = rows
        .get(title_y + 1)
        .map(|line| line.split_once('│').map_or(line.as_str(), |(left, _)| left))
        .unwrap_or("");
    assert!(
        row_summary.contains("Network Error"),
        "row summary shows the failure cause: {rows:?}"
    );
    assert!(
        !row_summary.contains("Unrelated activity after failure marker"),
        "activity does not displace the failure summary: {rows:?}"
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
    assert!(detail.contains("Completed checks marker"), "{detail:?}");
    assert!(
        !detail.contains("Inspect the failed turn's evidence"),
        "{detail:?}"
    );
    assert!(!detail.contains("NEEDS ATTENTION"), "{detail:?}");
    assert!(!detail.contains("Failed"), "{detail:?}");
}

#[test]
fn v2_g03_age() {
    // A pending request remains actionable without repeating timestamps in the
    // persistent Review pane.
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
    let buffer = render_buffer(&mut workspace, 160, 40);
    let detail = detail_pane(&buffer);
    let detail_flat = flat(&detail);
    assert!(
        detail_flat.contains("Waiting for approval · cargo test --locked synthetic"),
        "{detail:?}"
    );
    assert!(detail.matches("ago").count() <= 1, "{detail:?}");

    // Full-width session Review keeps one timestamp in its header and none
    // repeated in the body.
    let (sender, requests) = mpsc::channel();
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    let _ = requests.try_recv().expect("inspect request");
    workspace.finish(Ok(WorkspaceResponse::History(session_history_page(&[
        "Review",
    ]))));
    let full = glyph_lines(&render_buffer(&mut workspace, 160, 40)).join("\n");
    assert_eq!(
        full.matches("ago").count(),
        1,
        "the selected task shows exactly one timestamp: {full}"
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
    let buffer = render_buffer(&mut workspace, 160, 32);
    let detail = detail_pane(&buffer);
    let screen = glyph_lines(&buffer).join("\n");
    assert!(screen.contains("Unconfirmed"), "{screen}");
    assert!(!screen.contains("Unknown"), "{screen}");
    assert!(
        detail.contains("Latest synthetic activity"),
        "recorded activity remains readable: {detail:?}"
    );
    assert!(detail.matches("ago").count() <= 1, "{detail:?}");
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
    let buffer = render_buffer(&mut workspace, 160, 32);
    let detail = detail_pane(&buffer);
    let screen = glyph_lines(&buffer).join("\n");
    assert!(
        screen.lines().any(|line| line.contains("Completed")),
        "known classification appears on the selected row: {screen}"
    );
    assert!(detail.contains("Latest synthetic activity"), "{detail:?}");
    assert!(!detail.contains("Ready"), "{detail:?}");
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
            "long-detail ".repeat(15)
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
        !screen.contains("Selected task") && !screen.contains("Review ─"),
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
    let page = session_history_page(&["Review"]);
    workspace.finish(Ok(WorkspaceResponse::History(page)));

    let buffer = render_buffer(&mut workspace, 80, 24);
    let detail = glyph_lines(&buffer).join("\n");
    assert!(
        detail.contains("Review") && detail.contains("OBSERVED WORK"),
        "full-width Review is reachable at 80x24:\n{detail}"
    );
    assert!(
        detail.contains("synthetic-tail-token"),
        "long detail wraps into view without horizontal scrolling:\n{detail}"
    );
    assert!(
        detail
            .lines()
            .filter(|line| line.contains("long-detail"))
            .count()
            > 1,
        "long detail wraps across lines:\n{detail}"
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
        for (marker, expected_state) in [("TASK-FAILED", "Failed"), ("TASK-READY", "Completed")] {
            let y = rows
                .iter()
                .position(|line| {
                    line.split_once('│')
                        .map_or(line.as_str(), |(left, _)| left)
                        .contains(marker)
                })
                .unwrap_or_else(|| panic!("{width}x{height}: missing {marker}: {rows:?}"));
            let line = &rows[y];
            let list_side = line.split_once('│').map_or(line.as_str(), |(left, _)| left);
            assert!(
                list_side.trim_end().ends_with(expected_state),
                "{width}x{height}: state not right aligned for {marker}: {line:?}"
            );
            assert!(list_side.contains(marker) || width < 120 && list_side.contains('…'));
            if width < 120 {
                assert!(
                    list_side.contains('…'),
                    "{width}x{height}: a clipped wide title keeps the display-cell ellipsis: {rows:?}"
                );
            }
        }
        assert!(rows.iter().any(|line| line.contains("TASK-READY")));
        if width >= 120 {
            let detail = detail_pane(&buffer);
            let detail_flat = flat(&detail);
            assert!(
                detail.contains("OBSERVED WORK"),
                "{width}x{height}: {detail:?}"
            );
            assert!(
                detail.contains("NEEDS ATTENTION"),
                "{width}x{height}: {detail:?}"
            );
            assert!(
                detail_flat.contains("Failed: Network Error"),
                "{width}x{height}: {detail:?}"
            );
            assert!(
                detail_flat.contains("Next")
                    && detail_flat.contains("Inspect the failed turn's evidence"),
                "{width}x{height}: {detail:?}"
            );
            assert!(
                detail_flat.contains("检查失败"),
                "{width}x{height}: wide activity remains intact: {detail:?}"
            );
        }
    }
}
