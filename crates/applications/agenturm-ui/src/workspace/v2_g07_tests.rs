//! G07 acceptance tests for completed V2 command-center workflows.
//!
//! These fixtures drive the workspace boundary directly. Reader completions
//! are held and released by the test so stale-result order is deterministic.

use super::tests::{catalog, press, session, session_history_page, workspace_text};
use super::*;
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};
use std::collections::BTreeSet;
use std::sync::atomic::AtomicUsize;

const SIZES: [(u16, u16); 6] = [
    (180, 48),
    (120, 32),
    (120, 30),
    (100, 30),
    (80, 24),
    (60, 18),
];

fn fixture_sessions(count: usize) -> Vec<RecordedSession> {
    (0..count)
        .map(|index| {
            let mut row = session(
                "harness.codex",
                &format!("v2-g07-session-{index:02}"),
                "running",
                None,
            );
            row.updated_at_unix_ns = index as u64 + 1;
            row.task_title = Some(format!("G07-{index:02} · {}", "界".repeat(90)).into());
            row
        })
        .collect()
}

fn fixture_workspace(sessions: Vec<RecordedSession>) -> Workspace {
    let mut workspace = Workspace::new();
    workspace.agents.update(catalog(sessions));
    workspace
}

fn fixture_workspace_with_readers<'scope>(
    scope: &'scope std::thread::Scope<'scope, '_>,
    sessions: Vec<RecordedSession>,
    read: impl FnMut(WorkspaceRequest, Arc<AtomicBool>) -> Result<WorkspaceResponse, String>
    + Send
    + 'scope,
    refresh: impl FnMut(WorkspaceRequest, Arc<AtomicBool>) -> Result<WorkspaceResponse, String>
    + Send
    + 'scope,
) -> Workspace {
    let mut workspace = fixture_workspace(sessions);
    workspace.readers = Some(WorkspaceReaders {
        foreground: reader::Reader::spawn(scope, read),
        refresh: reader::Reader::spawn(scope, refresh),
    });
    workspace
}

fn buffer(workspace: &mut Workspace, width: u16, height: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| draw_workspace(frame, workspace))
        .unwrap();
    terminal.backend().buffer().clone()
}

fn buffer_text(buffer: &Buffer) -> String {
    (0..buffer.area.height)
        .map(|y| {
            let line = (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>();
            format!("{line}\n")
        })
        .collect()
}

fn page_with_older_cursor(title: &str, event_id: &str) -> HistoryPage {
    let mut page = session_history_page(&[title]);
    page.snapshot.history_snapshot_id = 42.into();
    page.snapshot.observations_truncated = true;
    page.features.continuation = Some(Box::new(ObservationPosition {
        observed_at_unix_ns: 7,
        harness_id: "harness.codex".into(),
        event_id: event_id.into(),
        revision: 0,
        snapshot_id: page.snapshot.history_snapshot_id,
    }));
    page
}

#[test]
fn v2_g07_sizes() {
    let monochrome = !colors();
    for (width, height) in SIZES {
        let mut workspace = fixture_workspace(fixture_sessions(18));
        let mut reachable = BTreeSet::new();
        for _ in 0..18 {
            let current = workspace.agents.current().unwrap();
            let identity = current.session_id.clone();
            let title_prefix = current.task_title.as_deref().unwrap()[..6].to_owned();
            let frame = buffer(&mut workspace, width, height);
            let screen = buffer_text(&frame);
            assert!(
                screen.contains(&title_prefix),
                "selected session {identity} is not visible at {width}×{height}: {screen}"
            );
            assert_eq!(frame.area.width, width);
            assert_eq!(frame.area.height, height);
            assert!(
                screen.contains("›"),
                "selected row marker remains visible at {width}×{height}: {screen}"
            );
            if monochrome {
                assert!(
                    frame
                        .content()
                        .iter()
                        .all(|cell| cell.fg == ratatui::style::Color::Reset
                            && cell.bg == ratatui::style::Color::Reset),
                    "NO_COLOR resets every cell at {width}×{height}"
                );
            } else {
                assert!(
                    frame
                        .content()
                        .iter()
                        .any(|cell| cell.fg != ratatui::style::Color::Reset
                            || cell.bg != ratatui::style::Color::Reset),
                    "normal theme renders palette colors at {width}×{height}"
                );
            }
            reachable.insert(identity);
            press(&mut workspace, &mpsc::channel().0, KeyCode::Down);
        }
        assert_eq!(
            reachable.len(),
            18,
            "every roster row is reachable at {width}×{height}"
        );
    }
}

#[test]
fn v2_g07_focus() {
    let mut alpha = session("harness.codex", "g07-alpha", "running", None);
    alpha.task_title = Some("G07 alpha task".into());
    let mut beta = session("harness.codex", "g07-beta", "running", None);
    beta.task_title = Some("G07 beta task".into());
    let (sender, requests) = mpsc::channel();
    let mut workspace = fixture_workspace(vec![alpha, beta]);

    assert_eq!(workspace.agents.current().unwrap().session_id, "g07-alpha");
    assert_eq!(workspace.focus(), keymap::Focus::CommandCenter);
    assert!(!press(&mut workspace, &sender, KeyCode::Char('/')));
    assert!(workspace.agents.editing);
    for ch in "beta".chars() {
        assert!(!press(&mut workspace, &sender, KeyCode::Char(ch)));
    }
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    assert!(!workspace.agents.editing);
    assert_eq!(workspace.agents.current().unwrap().session_id, "g07-beta");
    assert_eq!(workspace.focus(), keymap::Focus::CommandCenter);
    assert!(workspace_text(&mut workspace, 80, 24).contains("G07 beta task"));
    assert!(
        requests.try_recv().is_err(),
        "local search submits no host request"
    );

    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert!(workspace.agents.search.is_empty());
    assert_eq!(workspace.agents.current().unwrap().session_id, "g07-beta");
    assert_eq!(workspace.focus(), keymap::Focus::CommandCenter);
}

#[test]
fn v2_g07_stale() {
    std::thread::scope(|scope| {
        let mut workspace = fixture_workspace_with_readers(
            scope,
            fixture_sessions(2),
            |request, _| match request {
                WorkspaceRequest::History {
                    selection: HistorySelection::Session(row, _),
                    ..
                } => Ok(WorkspaceResponse::History(session_history_page(&[
                    &format!("History for {}", row.session_id),
                ]))),
                _ => panic!("unexpected foreground request"),
            },
            |_, _| panic!("no roster refresh expected"),
        );
        let (sender, _) = mpsc::channel();
        assert!(!press(&mut workspace, &sender, KeyCode::Enter));
        let stale_a = workspace
            .readers
            .as_ref()
            .unwrap()
            .foreground
            .wait_for_completion();

        for (width, height) in [(180, 48), (60, 18)] {
            let screen = workspace_text(&mut workspace, width, height);
            assert!(
                screen.contains("Session inspector"),
                "resize keeps the pending inspector visible: {screen}"
            );
        }
        assert!(!press(&mut workspace, &sender, KeyCode::Down));
        let selected_b = workspace.agents.current().unwrap().session_id.clone();
        assert!(!press(&mut workspace, &sender, KeyCode::Enter));
        let current_b = workspace
            .readers
            .as_ref()
            .unwrap()
            .foreground
            .wait_for_completion();
        assert!(workspace.accept_read(current_b));
        match &workspace.history.last().unwrap().selection {
            HistorySelection::Session(row, SessionView::Overview) => {
                assert_eq!(row.session_id, selected_b);
            }
            _ => panic!("accepted B did not open its selected session"),
        }
        assert!(
            workspace
                .history
                .last()
                .unwrap()
                .page
                .ui
                .selected_title()
                .unwrap()
                .contains(&selected_b)
        );
        assert!(
            !workspace.accept_read(stale_a),
            "A cannot replace accepted B"
        );

        let mut cancelled = fixture_workspace_with_readers(
            scope,
            fixture_sessions(2),
            |request, _| match request {
                WorkspaceRequest::History { .. } => {
                    Ok(WorkspaceResponse::History(session_history_page(&[
                        "late A history",
                    ])))
                }
                _ => panic!("unexpected foreground request"),
            },
            |_, _| panic!("no roster refresh expected"),
        );
        assert!(!press(&mut cancelled, &sender, KeyCode::Enter));
        let stale_esc = cancelled
            .readers
            .as_ref()
            .unwrap()
            .foreground
            .wait_for_completion();
        assert!(!press(&mut cancelled, &sender, KeyCode::Esc));
        assert!(cancelled.history.is_empty());
        assert!(
            !cancelled.accept_read(stale_esc),
            "Escape fences a completed read"
        );
    });
}

#[test]
fn v2_g07_refresh() {
    let refresh_index = Arc::new(AtomicUsize::new(0));
    std::thread::scope(|scope| {
        let mut alpha = session("harness.codex", "g07-alpha", "running", None);
        alpha.task_title = Some("G07 alpha task".into());
        let mut beta = session("harness.codex", "g07-beta", "running", None);
        beta.task_title = Some("G07 beta task".into());
        let index = Arc::clone(&refresh_index);
        let mut workspace = fixture_workspace_with_readers(
            scope,
            vec![alpha, beta],
            |_, _| panic!("no foreground read expected"),
            move |request, _| {
                assert!(matches!(request, WorkspaceRequest::Sessions(_)));
                let ordinal = index.fetch_add(1, Ordering::SeqCst);
                let mut alpha = session("harness.codex", "g07-alpha", "running", None);
                alpha.task_title = Some("G07 alpha refreshed".into());
                let mut beta = session("harness.codex", "g07-beta", "running", None);
                beta.task_title = Some(
                    if ordinal == 0 {
                        "G07 beta stale refresh A"
                    } else {
                        "G07 beta accepted refresh B"
                    }
                    .into(),
                );
                Ok(WorkspaceResponse::Sessions(catalog(vec![alpha, beta])))
            },
        );
        let (sender, _) = mpsc::channel();
        assert!(!press(&mut workspace, &sender, KeyCode::Char('R')));
        let stale_a = workspace
            .readers
            .as_ref()
            .unwrap()
            .refresh
            .wait_for_completion();

        assert!(!press(&mut workspace, &sender, KeyCode::Char('/')));
        for ch in "beta".chars() {
            assert!(!press(&mut workspace, &sender, KeyCode::Char(ch)));
        }
        assert!(!press(&mut workspace, &sender, KeyCode::Enter));
        assert_eq!(workspace.agents.current().unwrap().session_id, "g07-beta");
        for (width, height) in [(180, 48), (120, 30), (60, 18)] {
            let screen = workspace_text(&mut workspace, width, height);
            assert!(
                screen.contains("G07 beta task"),
                "selection survives resize: {screen}"
            );
        }

        assert!(!press(&mut workspace, &sender, KeyCode::Char('R')));
        let accepted_b = workspace
            .readers
            .as_ref()
            .unwrap()
            .refresh
            .wait_for_completion();
        assert!(workspace.accept_refresh(accepted_b));
        assert_eq!(workspace.agents.current().unwrap().session_id, "g07-beta");
        assert_eq!(
            workspace.agents.current().unwrap().task_title.as_deref(),
            Some("G07 beta accepted refresh B")
        );
        assert!(
            !workspace.accept_refresh(stale_a),
            "stale refresh A cannot replace B"
        );
    });
}

#[test]
fn v2_g07_failure() {
    std::thread::scope(|scope| {
        let mut workspace = fixture_workspace_with_readers(
            scope,
            fixture_sessions(1),
            |request, _| match request {
                WorkspaceRequest::History { .. } => {
                    Err(format!("history lookup failed for {}", "a".repeat(32)))
                }
                _ => panic!("unexpected foreground request"),
            },
            |_, _| panic!("no roster refresh expected"),
        );
        let (sender, _) = mpsc::channel();
        assert!(!press(&mut workspace, &sender, KeyCode::Enter));
        let failure = workspace
            .readers
            .as_ref()
            .unwrap()
            .foreground
            .wait_for_completion();
        assert!(workspace.accept_read(failure));
        assert!(workspace.foreground_read.is_none());
        assert!(workspace.pending.is_none());
        let message = workspace.message.as_deref().unwrap();
        assert_eq!(
            message,
            "Could not load the selected history or complete the action"
        );
        assert!(!message.contains(&"a".repeat(32)));
    });
}

#[test]
fn v2_g07_refresh_failure() {
    std::thread::scope(|scope| {
        let mut workspace = fixture_workspace_with_readers(
            scope,
            fixture_sessions(1),
            |_, _| panic!("no foreground read expected"),
            |request, _| {
                assert!(matches!(request, WorkspaceRequest::Sessions(_)));
                Err(format!("refresh lookup failed for {}", "f".repeat(32)))
            },
        );
        let (sender, _) = mpsc::channel();
        assert!(!press(&mut workspace, &sender, KeyCode::Char('R')));
        assert!(workspace.roster_refresh.is_some());
        let failure = workspace
            .readers
            .as_ref()
            .unwrap()
            .refresh
            .wait_for_completion();
        assert!(workspace.accept_refresh(failure));
        assert!(workspace.roster_refresh.is_none());
        let message = workspace.message.as_deref().unwrap();
        assert_eq!(message, "Could not refresh sessions");
        assert!(!message.contains(&"f".repeat(32)));
    });
}

#[test]
fn v2_g07_advanced() {
    std::thread::scope(|scope| {
        let page_index = Arc::new(AtomicUsize::new(0));
        let index = Arc::clone(&page_index);
        let row = session("harness.codex", "g07-paged", "running", None);
        let mut workspace = fixture_workspace(vec![row.clone()]);
        workspace.history.push(HistoryView::new(
            HistorySelection::Session(row, SessionView::Overview),
            page_with_older_cursor("G07 initial page", "initial-cursor"),
        ));
        workspace.readers = Some(WorkspaceReaders {
            foreground: reader::Reader::spawn(scope, move |request, _| {
                let WorkspaceRequest::History { before, .. } = request else {
                    panic!("unexpected paging request");
                };
                assert!(before.is_some(), "older-page request carries a cursor");
                let ordinal = index.fetch_add(1, Ordering::SeqCst);
                let title = if ordinal == 0 {
                    "G07 page A"
                } else {
                    "G07 page B"
                };
                Ok(WorkspaceResponse::History(page_with_older_cursor(
                    title,
                    &format!("cursor-{ordinal}"),
                )))
            }),
            refresh: reader::Reader::spawn(scope, |_, _| panic!("no roster refresh expected")),
        });
        let (sender, _) = mpsc::channel();
        assert!(!press(&mut workspace, &sender, KeyCode::Char(']')));
        let stale_a = workspace
            .readers
            .as_ref()
            .unwrap()
            .foreground
            .wait_for_completion();
        for (width, height) in [(180, 48), (100, 30), (60, 18)] {
            let screen = workspace_text(&mut workspace, width, height);
            assert!(
                screen.contains("G07 initial page"),
                "resize preserves page A origin: {screen}"
            );
        }
        assert!(!press(&mut workspace, &sender, KeyCode::Char(']')));
        let accepted_b = workspace
            .readers
            .as_ref()
            .unwrap()
            .foreground
            .wait_for_completion();
        assert!(workspace.accept_read(accepted_b));
        assert_eq!(
            workspace.history.last().unwrap().page.ui.selected_title(),
            Some("G07 page B")
        );
        assert!(
            !workspace.accept_read(stale_a),
            "older page A cannot replace B"
        );
    });
}
