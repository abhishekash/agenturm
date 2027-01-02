//! Reproducible, public-metadata-only visual fixtures for the command center.
//!
//! Run this test in a fresh process with NO_COLOR=1 for monochrome coverage.
//! AGENTURM_UI_CAPTURE_DIR optionally exports the actual TestBackend cells;
//! scripts/render_rust_command_center.py renders those cells for visual review.

use super::*;
use crate::visual_fixture::capture;
use agenturm_kernel::{FileChange, Observation, ObservationIdentity, ObservationKind};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};

fn task(id: &str, title: &str, state: &str, project: &str, minutes: u64) -> RecordedSession {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64;
    RecordedSession {
        harness_id: "harness.codex".into(),
        provider_display_name: None,
        session_id: id.into(),
        worker_id: None,
        task_title: Some(title.into()),
        native_context: None,
        project_path: Some(project.into()),
        project_origin: Some(ProjectOrigin::NativeRecordedWorkspace),
        updated_at_unix_ns: now.saturating_sub(minutes * 60_000_000_000),
        snapshot_id: 42.into(),
        state: Some(state.into()),
        reason: None,
        turn_id: None,
        worker_failures: Vec::new(),
        worker_failures_truncated: false,
        parent_session_id: None,
        relationship_kind: None,
        review_version: ReviewVersion {
            receipt_sequence: 1,
            retained_observations: 1,
        },
        reviewed: false,
        review_status_known: true,
        pending_status_known: true,
        history_identity: None,
        pending_requests: Vec::new(),
        home_evidence: HomeEvidence::default(),
    }
}

fn fixture() -> AgentList {
    let project = "/home/developer/workspaces/platform/team/agenturm";
    let mut parent = task(
        "fixture-parent-opaque",
        "Implement agent tool hierarchy",
        "running",
        project,
        2,
    );
    parent.native_context = Some(Box::new(NativeSessionContext {
        last_activity: Some("Verified tool permissions and session routing".into()),
        model_provider: Some("openai".into()),
        ..NativeSessionContext::default()
    }));
    let mut worker = task("fixture-worker-opaque", "Mira", "waiting", project, 3);
    worker.parent_session_id = Some(parent.session_id.clone());
    worker.relationship_kind = Some(RelationshipKind::Delegated);
    worker.worker_id = Some("worker-mira".into());
    let mut reviewer = task("fixture-reviewer-opaque", "Sol", "completed", project, 4);
    reviewer.parent_session_id = Some(parent.session_id.clone());
    reviewer.relationship_kind = Some(RelationshipKind::Delegated);
    reviewer.worker_id = Some("worker-sol".into());
    let mut unicode = task(
        "fixture-unicode-opaque",
        "修复重试 · Cafe\u{301} 👩‍💻",
        "completed",
        project,
        7,
    );
    unicode.native_context = Some(Box::new(NativeSessionContext {
        agent_name: Some("Unicode checks".into()),
        ..NativeSessionContext::default()
    }));
    let mut claude = task(
        "fixture-claude-opaque",
        "Review release notes",
        "completed",
        project,
        12,
    );
    claude.harness_id = "harness.claude".into();
    let sessions = vec![
        parent,
        worker,
        reviewer,
        task(
            "fixture-prompts-opaque",
            "Repair prompt history",
            "completed",
            project,
            5,
        ),
        unicode,
        task(
            "fixture-release-opaque",
            "Publish native bundle",
            "completed",
            project,
            9,
        ),
        claude,
        task(
            "fixture-failure-opaque",
            "Investigate timeout regression",
            "failed",
            project,
            15,
        ),
        task(
            "fixture-layout-opaque",
            "Refine task list spacing",
            "completed",
            project,
            20,
        ),
        task(
            "fixture-docs-opaque",
            "Document supported terminals",
            "completed",
            project,
            25,
        ),
        task(
            "fixture-unknown-opaque",
            "Imported session",
            "unrecognized",
            project,
            30,
        ),
        task(
            "fixture-idle-opaque",
            "Update packaging checks",
            "idle",
            project,
            35,
        ),
        task(
            "fixture-other-opaque",
            "Assess Rust plugin architecture",
            "completed",
            "/home/developer/workspaces/research/lab/agenturm",
            50,
        ),
        task(
            "fixture-other2-opaque",
            "Prepare API integration",
            "running",
            "/work/customer-portal",
            60,
        ),
    ];
    let mut agents = AgentList::default();
    agents.update(SessionCatalog {
        sessions,
        request_continuation: None,
        local_history_file: None,
        older: Some(SessionCursor {
            harness_id: "harness.codex".into(),
            session_id: "fixture-cursor-opaque".into(),
            updated_at_unix_ns: 1,
            snapshot_id: 42.into(),
        }),
        notice: None,
        local_day: 1..u64::MAX,
    });
    agents
}

fn long_catalog(len: usize) -> SessionCatalog {
    let sessions = (0..len)
        .map(|i| {
            let mut row = task(
                &format!("session-{i:04}"),
                &format!("任务 {i:04} · Cafe\u{301} 👩‍💻"),
                "completed",
                &format!("/work/team-{:03}/项目", i % (len / 5)),
                0,
            );
            row.updated_at_unix_ns = 0;
            if i % 3 == 0 {
                row.native_context = Some(Box::new(NativeSessionContext {
                    agent_role: Some("Réviseur · 修复".into()),
                    ..NativeSessionContext::default()
                }));
            }
            row
        })
        .collect();
    SessionCatalog {
        sessions,
        request_continuation: None,
        local_history_file: None,
        older: Some(SessionCursor {
            harness_id: "harness.codex".into(),
            session_id: "long-catalog-cursor".into(),
            updated_at_unix_ns: 0,
            snapshot_id: 42.into(),
        }),
        notice: None,
        local_day: 1..u64::MAX,
    }
}

fn long_evidence(len: usize) -> crate::UiModel {
    let id = ExtensionId::parse("fixture.activity").unwrap();
    let mut ui = crate::UiModel::default();
    ui.panes.push(crate::Pane {
        id: Some(id.clone()),
        title: "Activity".into(),
        rows: Vec::new(),
    });
    let spec = crate::EvidenceSpec {
        title: "Activity",
        inspector: "Event detail",
        columns: &[("Event", 2), ("Type", 2), ("Text", 3)],
        empty: "No events",
    };
    ui.evidence.insert(
        id,
        spec.table(
            (0..len)
                .map(|i| crate::EvidenceRow {
                    cells: vec![
                        format!("event-{i:04}"),
                        "Same display label".into(), // Membership must not depend on translated text.
                        format!("任务 {i:04}"),
                    ],
                    details: vec![agenturm_kernel::MetricRow {
                        label: "Recorded context".into(),
                        value: "CAFÉ · 修复 👩‍💻 · Cafe\u{301}".into(),
                    }],
                })
                .collect(),
        ),
    );
    ui.evidence.values_mut().next().unwrap().native_request_rows = (0..len).step_by(3).collect();
    ui
}

#[test]
#[ignore = "release-mode render microbenchmark; no timing assertions"]
fn profile_long_roster_and_evidence() {
    const FRAMES: usize = 300;
    fn report(name: &str, len: usize, mut draw: impl FnMut(usize)) {
        for frame in 0..20 {
            draw(frame);
        }
        let mut samples = (0..FRAMES)
            .map(|frame| {
                let start = Instant::now();
                draw(frame);
                start.elapsed().as_micros()
            })
            .collect::<Vec<_>>();
        samples.sort_unstable();
        eprintln!(
            "{name} ({len} rows) at 120×32: p50={}µs p95={}µs",
            samples[FRAMES / 2],
            samples[FRAMES * 95 / 100 - 1],
        );
    }

    for len in [200, 1_000] {
        let mut agents = AgentList::default();
        agents.update(long_catalog(len));
        let mut terminal = Terminal::new(TestBackend::new(120, 32)).unwrap();
        report("roster", len, |frame| {
            agents.selection.select(Some(len / 2 + frame % (len / 3)));
            terminal
                .draw(|frame| draw_agents(frame, &mut agents, false, None))
                .unwrap();
        });
        let mut ui = long_evidence(len);
        ui.evidence_filter_key(KeyCode::Char('/'));
        for ch in "café 修复".chars() {
            ui.evidence_filter_key(KeyCode::Char(ch));
        }
        ui.evidence_filter_key(KeyCode::Enter);
        let mut terminal = Terminal::new(TestBackend::new(120, 32)).unwrap();
        report("filtered evidence", len, |frame| {
            ui.scroll = len / 2 + frame % (len / 3);
            terminal
                .draw(|frame| {
                    ui.set_viewport(frame.area().width, frame.area().height);
                    crate::draw(frame, &ui, false, None);
                })
                .unwrap();
        });
    }
}

#[test]
fn long_roster_window_keeps_selected_row_visible_through_scroll_and_resize() {
    let mut agents = AgentList::default();
    let mut catalog = long_catalog(500);
    for (index, row) in catalog.sessions.iter_mut().enumerate() {
        if index % 7 == 0 {
            record_request(row, "codex_approval_request", "long-catalog-approval", true);
        } else if index % 11 == 0 {
            row.state = Some("interrupted".into());
            row.reason = Some("transport_timeout".into());
        }
    }
    agents.update(catalog);
    let mut terminal = Terminal::new(TestBackend::new(60, 18)).unwrap();
    for (width, height, positions) in [
        (60, 18, [0, 1, 280, 281, 282]),
        (80, 24, [282, 283, 284, 279, 278]),
        (120, 32, [278, 279, 498, 499, 500]),
        (60, 18, [500, 499, 498, 238, 0]),
    ] {
        terminal.backend_mut().resize(width, height);
        for position in positions {
            agents.show_more_selected = position == 500;
            agents.selection.select(Some(position.min(499)));
            terminal
                .draw(|frame| draw_agents(frame, &mut agents, false, None))
                .unwrap();
            let actual = terminal.backend().buffer();
            assert_eq!(agents.selection.selected(), Some(position.min(499)));
            let focused = glyph_lines(actual)
                .into_iter()
                .find(|line| line.contains('›'))
                .unwrap_or_else(|| panic!("{width}×{height} position {position}: no selection"));
            if agents.show_more_selected {
                assert!(focused.contains("Show more"), "{focused}");
                assert!(agents.current().is_none());
            } else {
                let row = agents.current().expect("selected row");
                assert!(
                    focused.contains(row.task_title.as_deref().unwrap()),
                    "{width}×{height} position {position}: {focused}"
                );
            }
            for line in glyph_lines(actual) {
                assert!(
                    usize::from(line.cell_width()) <= usize::from(width),
                    "{width}×{height} overflow: {line:?}"
                );
            }
        }
    }
}

#[test]
fn roster_render_facts_refresh_with_visibility_and_catalog() {
    let mut catalog = long_catalog(5);
    catalog.sessions.truncate(2);
    catalog.sessions[0].task_title = Some("修复 retained task".into());
    catalog.sessions[0].project_path = Some("/work/primary/项目".into());
    catalog.sessions[1].task_title = catalog.sessions[0].task_title.clone();
    catalog.sessions[1].project_path = Some("/work/other/项目".into());
    catalog.sessions[1].state = Some("failed".into());
    let mut agents = AgentList::default();
    agents.update(catalog);
    let text = glyph_lines(&render(&mut agents, 80, 24, false, None)).join("\n");
    for expected in [
        "1 needs attention · 0 working · 1 completed",
        "NEEDS ATTENTION",
        "COMPLETED",
        "修复 retained task",
        "other/项目",
        "primary/项目",
        "Show more · Enter / ]",
    ] {
        assert!(text.contains(expected), "missing {expected}:\n{text}");
    }
    assert!(text.matches("修复 retained task").count() >= 2, "{text}");

    agents.filter = Filter::Finished;
    agents.apply_filters(None);
    let text = glyph_lines(&render(&mut agents, 80, 24, false, None)).join("\n");
    assert!(text.contains("[Completed 1]"), "{text}");
    assert!(text.contains("1 shown"), "{text}");
    assert!(!text.contains("NEEDS ATTENTION"), "{text}");
    assert!(!text.contains("Failed: Turn failed"), "{text}");
    let identity = agents.current().map(session_key).unwrap();
    let mut row = agents.current().unwrap().clone();
    row.task_title = Some("修复 enriched task".into());
    agents.update(SessionCatalog {
        sessions: vec![row],
        older: None,
        request_continuation: None,
        local_history_file: None,
        notice: None,
        local_day: 1..u64::MAX,
    });
    let text = glyph_lines(&render(&mut agents, 80, 24, false, None)).join("\n");
    assert_eq!(agents.current().map(session_key), Some(identity));
    assert!(text.contains("修复 enriched task"), "{text}");
    assert!(text.contains("[Completed 1]"), "{text}");
    assert!(!text.contains("primary/项目"), "{text}");
    assert!(
        text.lines()
            .any(|line| line.contains('›') && line.contains("修复 enriched task")),
        "{text}"
    );
}

#[test]
fn evidence_projection_keeps_exact_unicode_row_focused_through_resize() {
    let mut ui = long_evidence(200);
    ui.scroll = 93;
    assert_eq!(ui.toggle_activity_requests(), Some(true));
    let before = ui.evidence_visible().unwrap().as_ptr();
    assert!(ui.evidence_filter_key(KeyCode::Char('/')));
    for ch in "café -009".chars() {
        assert!(ui.evidence_filter_key(KeyCode::Char(ch)));
    }
    assert_eq!(
        ui.evidence_visible().unwrap().as_ptr(),
        before,
        "a draft does not filter rows"
    );
    assert!(ui.evidence_filter_key(KeyCode::Enter));
    assert_eq!(ui.evidence_visible(), Some(&[90, 93, 96, 99][..]));
    assert_eq!(ui.evidence_actual_row(), Some(93));
    let projection = ui.evidence_visible().unwrap().as_ptr();
    let mut terminal = Terminal::new(TestBackend::new(60, 18)).unwrap();
    for (width, height, index) in [(60, 18, 93), (80, 24, 96), (120, 32, 96), (60, 18, 96)] {
        terminal.backend_mut().resize(width, height);
        ui.set_viewport(width, height);
        terminal
            .draw(|frame| crate::draw(frame, &ui, false, None))
            .unwrap();
        let text = glyph_lines(terminal.backend().buffer());
        let focused = text.iter().find(|line| line.contains('›')).unwrap();
        assert!(focused.contains(&format!("event-{index:04}")), "{focused}");
        assert!(
            text.iter()
                .any(|line| line.contains("CAFÉ · 修复 👩‍💻 · Cafe\u{301}")),
            "{text:?}"
        );
        assert_eq!(ui.evidence_actual_row(), Some(index));
        assert_eq!(ui.evidence_visible().unwrap().as_ptr(), projection);
        if index == 93 {
            ui.handle_key(KeyCode::Down);
        }
    }
    assert!(ui.evidence_filter_key(KeyCode::Esc));
    assert_eq!(ui.evidence_actual_row(), Some(96));
    assert_eq!(ui.toggle_activity_requests(), Some(false));
    assert_eq!(ui.evidence_visible(), None);
    assert_eq!(ui.evidence_actual_row(), Some(96));
}

fn render(
    agents: &mut AgentList,
    width: u16,
    height: u16,
    pending: bool,
    message: Option<&str>,
) -> Buffer {
    render_frame(width, height, |frame| {
        draw_agents(frame, agents, pending, message)
    })
}

fn render_frame(width: u16, height: u16, draw: impl FnOnce(&mut Frame)) -> Buffer {
    // Optional visual-review runs load a real theme preference from the
    // caller's isolated XDG_CONFIG_HOME. The picker reads it through the same
    // API as the application; no test mutates environment or user settings.
    let _appearance = std::env::var_os("AGENTURM_UI_CAPTURE_THEME").map(|_| theme::Picker::new());
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            frame.render_widget(
                Block::default().style(surface(theme::palette().canvas)),
                frame.area(),
            );
            draw(frame);
        })
        .unwrap();
    terminal.backend().buffer().clone()
}

fn lines(buffer: &Buffer) -> Vec<String> {
    (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect()
        })
        .collect()
}

// Read terminal glyphs without the continuation cells of wide graphemes.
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

#[test]
fn last_state_keeps_requests_and_lifecycle_separate_from_tool_results() {
    let mut catalog = attention_fixture(AttentionVariant::Base).catalog;
    catalog.sessions.truncate(1);
    let row = &mut catalog.sessions[0];
    let requests = std::mem::take(&mut row.pending_requests);
    row.task_title = None;
    row.provider_display_name = Some("Pilot".into());
    row.native_context = Some(Box::new(NativeSessionContext {
        last_activity: Some("Tool call succeeded".into()),
        ..NativeSessionContext::default()
    }));
    row.updated_at_unix_ns = 0;
    let mut agents = AgentList {
        time_scope: TimeScope::History,
        ..AgentList::default()
    };
    for (state, complete, open, expected) in [
        (None, true, false, "Unconfirmed"),
        (Some("unrecognized"), false, false, "Unconfirmed"),
        (Some("running"), false, false, "Working"),
        (Some("completed"), false, false, "Completed"),
        (Some("completed"), true, false, "Completed"),
        (Some("failed"), false, false, "Failed"),
        (Some("interrupted"), false, false, "Interrupted"),
        (Some("running"), true, true, "Approval"),
        (Some("completed"), false, true, "Completed"),
    ] {
        let row = &mut catalog.sessions[0];
        row.state = state.map(str::to_owned);
        row.pending_status_known = complete;
        row.pending_requests = if open { requests.clone() } else { Vec::new() };
        agents.update(catalog.clone());
        let outcome = crate::outcome::agent_outcome(agents.current().unwrap());
        assert_eq!(
            outcome.status_label, expected,
            "{state:?} {complete} {open}"
        );
        if !complete && !open && matches!(state, Some("running" | "completed")) {
            assert!(matches!(
                command_center::status(agents.current().unwrap()),
                command_center::RosterStatus::LastReported(_)
            ));
        }
        let buffer = render(&mut agents, 160, 32, false, None);
        let rows = glyph_lines(&buffer);
        let row_y = rows
            .iter()
            .position(|line| {
                line.split_once('│')
                    .map_or(line.as_str(), |(left, _)| left)
                    .contains("Pilot session")
            })
            .unwrap_or_else(|| panic!("row missing for {state:?}: {rows:?}"));
        let left = rows[row_y]
            .split_once('│')
            .map_or(rows[row_y].as_str(), |(left, _)| left);
        assert!(left.contains(expected), "{state:?}: {left:?}");
        assert!(
            !left.contains("Tool call succeeded"),
            "tool result is not promoted into the status line: {left:?}"
        );
        let review = rows
            .iter()
            .filter_map(|line| line.split_once('│').map(|(_, right)| right.trim()))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(review.contains("Review"), "{review}");
        assert!(
            !review.contains("Tool call succeeded"),
            "tool result is not Review evidence: {review}"
        );
        if open && state == Some("running") {
            assert!(review.contains("Waiting for approval"), "{review}");
        } else {
            assert!(!review.contains("Waiting for approval"), "{review}");
        }
        assert!(!rows.join("\n").contains("Unknown"));
    }
    let row = &mut catalog.sessions[0];
    row.pending_requests.clear();
    row.state = Some("completed".into());
    row.pending_status_known = true;
    row.provider_display_name = Some("Independent reader".into());
    agents.update(catalog);
    let split = glyph_lines(&render(&mut agents, 120, 24, false, None));
    let text = split.join("\n");
    assert!(text.contains("Independent reader"), "{split:?}");
    assert!(text.contains("Completed"), "{split:?}");
    assert!(text.contains("Review ─"), "{split:?}");
}

#[test]
fn mixed_provider_roster_shows_each_agent_name_in_full() {
    let project = "/work/agenturm";
    let codex = task(
        "codex-opaque",
        "Repair retry handling",
        "running",
        project,
        1,
    );
    let mut claude = task(
        "claude-opaque",
        "Review release notes",
        "completed",
        project,
        2,
    );
    claude.harness_id = "harness.claude".into();
    let mut agents = AgentList::default();
    agents.update(SessionCatalog {
        sessions: vec![codex, claude],
        request_continuation: None,
        local_history_file: None,
        older: None,
        notice: None,
        local_day: 1..u64::MAX,
    });
    let mut terminal = Terminal::new(TestBackend::new(120, 32)).unwrap();
    for (title, provider) in [
        ("Repair retry handling", "Codex"),
        ("Review release notes", "Claude Code"),
    ] {
        let position = agents
            .visible
            .iter()
            .position(|item| {
                let row = &agents.catalog.as_ref().unwrap().sessions[item.index];
                row.task_title.as_deref() == Some(title) && row.provider_label() == provider
            })
            .unwrap();
        agents.selection.select(Some(position));
        terminal
            .draw(|frame| draw_agents(frame, &mut agents, false, None))
            .unwrap();
        let rows = glyph_lines(terminal.backend().buffer());
        let full = rows.join("\n");
        let row = rows
            .iter()
            .find(|line| line.contains(title))
            .unwrap_or_else(|| panic!("missing {title}: {rows:?}"));
        assert!(row.contains(title), "{rows:?}");
        assert!(
            full.contains("Review ─"),
            "split Review pane missing: {rows:?}"
        );
        let detail = rows
            .iter()
            .filter_map(|line| line.split_once('│').map(|(_, right)| right.trim()))
            .collect::<Vec<_>>()
            .join(" ");
        let flat_detail = detail.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            flat_detail.contains("No request, reply, or observed work is available for this run."),
            "Review empty structure missing: {rows:?}"
        );
        assert!(!full.contains("codex-opaque") && !full.contains("claude-opaque"));
    }
}

#[test]
fn palette_repaints_without_moving_the_underlying_task_through_resize() {
    let mut agents = fixture();
    let identity = session_key(agents.current().unwrap());
    let mut menu = crate::palette::Palette::default();
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let paint = |term: &mut Terminal<TestBackend>,
                 agents: &mut AgentList,
                 menu: &crate::palette::Palette| {
        term.draw(|frame| {
            frame.render_widget(
                Block::default().style(surface(theme::palette().canvas)),
                frame.area(),
            );
            draw_agents(frame, agents, false, None);
            menu.draw(frame);
        })
        .unwrap();
    };
    paint(&mut term, &mut agents, &menu);
    let baseline = term.backend().buffer().clone();
    menu.open_commands(vec![
        crate::palette::Entry::command(
            "sessions",
            "Session history",
            "Browse recorded sessions.",
            "History",
        ),
        crate::palette::Entry::command(
            "prompts",
            "Prompt history",
            "Read the selected session’s prompts.",
            "History",
        ),
        crate::palette::Entry::unavailable(
            "source",
            "Open source",
            "No source selected.",
            "Evidence",
        ),
    ]);
    for (width, height) in [(80, 24), (120, 24), (60, 18), (80, 24)] {
        term.backend_mut().resize(width, height);
        term.resize(Rect::new(0, 0, width, height)).unwrap();
        paint(&mut term, &mut agents, &menu);
        let buf = term.backend().buffer();
        assert!(
            glyph_lines(buf)
                .iter()
                .any(|l| l.contains("▏type to search"))
        );
        assert_eq!(menu.selected().unwrap().key, "sessions");
        assert!(
            !buf.content()
                .chunks(usize::from(width))
                .next_back()
                .unwrap()
                .iter()
                .any(|cell| cell.modifier.contains(Modifier::BOLD)),
            "inactive roster shortcuts must not compete with the chooser"
        );
        capture("commands", buf);
    }
    for (query, label) in [("hist", "commands-edited"), ("zzz", "commands-empty")] {
        for ch in query.chars() {
            menu.key(plain_code(KeyCode::Char(ch)));
        }
        paint(&mut term, &mut agents, &menu);
        let buf = term.backend().buffer();
        assert!(
            glyph_lines(buf)
                .iter()
                .any(|l| l.contains(&format!("{query}▏")))
        );
        if label == "commands-empty" {
            assert!(glyph_lines(buf).iter().any(|l| l.contains("No matches")));
        }
        capture(label, buf);
    }
    menu.key(plain_code(KeyCode::Esc));
    paint(&mut term, &mut agents, &menu);
    // A terminal never paints the trailing cell of a wide glyph. TestBackend
    // can retain its old style there; compare the cells a person actually sees.
    for y in 0..baseline.area.height {
        let mut x = 0;
        while x < baseline.area.width {
            assert_eq!(
                term.backend().buffer()[(x, y)],
                baseline[(x, y)],
                "stale cell at {x},{y}"
            );
            x += baseline[(x, y)].symbol().cell_width().max(1);
        }
    }
    assert_eq!(session_key(agents.current().unwrap()), identity);
}

#[test]
fn command_center_pinned_frames_keep_tasks_and_controls_readable() {
    for (width, height) in [(160, 40), (120, 32), (120, 24), (80, 24), (60, 18)] {
        let mut agents = fixture();
        let identity = session_key(agents.current().unwrap());
        let buffer = render(&mut agents, width, height, false, None);
        let rendered = lines(&buffer);
        let text = rendered.join("\n");
        assert!(rendered[0].contains("AGENTURM"), "{width}×{height}: {text}");
        if width >= 80 {
            assert!(
                rendered[0].contains("F2 Themes"),
                "{width}×{height}: {text}"
            );
        }
        for expected in [
            "1 Agents",
            "All",
            "Needs attention",
            "Working",
            "Completed",
            "/ Search",
            "NEEDS ATTENTION",
            "WORKING",
            "COMPLETED",
            "Implement agent tool",
            "Mira",
            "Enter Review",
            "? help",
        ] {
            assert!(
                text.contains(expected),
                "{width}×{height}: missing {expected}\n{text}"
            );
        }
        assert_eq!(
            session_key(agents.current().unwrap()),
            identity,
            "resize preserves exact selection"
        );
        assert_eq!(
            text.contains("Review ─"),
            width >= 120,
            "preview folds away before reducing task readability"
        );
        assert!(
            !text.contains("fixture-parent-opaque"),
            "opaque identifiers belong in details"
        );
        assert!(
            !text.contains("codex_task_complete"),
            "raw lifecycle codes are unnecessary roster chrome"
        );
        assert!(
            rendered.last().unwrap().contains("? help"),
            "footer remains reachable at the floor"
        );
        if width >= 160 {
            assert!(
                text.contains("OBSERVED WORK")
                    || text.contains("NEEDS ATTENTION")
                    || text.contains("No request, reply, or observed work"),
                "split Review pane shows its outcome structure"
            );
        }
        if !colors() {
            assert!(
                buffer
                    .content()
                    .iter()
                    .all(|cell| cell.fg == Color::Reset && cell.bg == Color::Reset),
                "NO_COLOR drops palette values"
            );
            assert!(
                buffer
                    .content()
                    .iter()
                    .any(|cell| cell.modifier.contains(Modifier::REVERSED)),
                "selection remains visible without color"
            );
        }
        let find = |y: u16, label: &str| -> u16 {
            glyph_lines(&buffer)[usize::from(y)]
                .split_once(label)
                .unwrap()
                .0
                .cell_width()
        };
        let nav = &buffer[(find(1, "1 Agents"), 1)];
        let filter = &buffer[(find(2, "[All"), 2)];
        assert!(nav.modifier.contains(Modifier::BOLD | Modifier::UNDERLINED));
        assert!(
            !filter
                .modifier
                .intersects(Modifier::UNDERLINED | Modifier::REVERSED)
        );
        if colors() {
            assert_ne!(filter.bg, theme::palette().cursor);
        }
        for y in 4..height - 2 {
            let seams = (0..width)
                .filter(|&x| buffer[(x, y)].symbol() == "│")
                .count();
            assert_eq!(
                seams,
                usize::from(width >= 120),
                "only the preview owns a seam: row {y}"
            );
        }
        let foot = height - 1;
        let enter = find(foot, "Enter Review");
        assert!(buffer[(enter, foot)].modifier.contains(Modifier::BOLD));
        assert!(!buffer[(enter + 6, foot)].modifier.contains(Modifier::BOLD));
        capture("tasks", &buffer);
    }
}

fn record_request(owner: &mut RecordedSession, reason: &str, event: &str, seen: bool) {
    let mut anchor = WorkAnchor::from(&*owner);
    anchor.turn.clone_from(&owner.turn_id);
    owner.pending_requests.push(RequestEntry {
        owner: anchor,
        event_id: event.into(),
        revision: 0,
        timestamp: owner.updated_at_unix_ns,
        reason: reason.into(),
        kind: None,
        command: None,
        seen,
        proof: RequestProof {
            snapshot_id: owner.snapshot_id,
            history_identity: owner.history_identity.clone(),
        },
    });
}

const BILLING_SOURCE: &str = "harness.codex.2ac379be614865d30f98bade9b77d921";
const CLI_SOURCE: &str = "harness.kiro.194ca796ce4a08fbbf4dc95c465abc4a";
const WEB_SOURCE: &str = "harness.pi.4bfe167b16c9a0ed67a44e4aa357b81f";
const DOCS_SOURCE: &str = "harness.claude.7352d21d51cd97afeb8868f1dad01b77";
const BILLING_SESSION: &str = "b47a20e9-408a-403a-a897-e223c73d823d";
const APPROVAL_EVENT: &str = "e-8f634a";
const INPUT_EVENT: &str = "e-f69e20";

enum AttentionVariant {
    Base,
    TwoRequestsInTurn,
    SameNamedWorkers,
}

struct AttentionFixture {
    catalog: SessionCatalog,
    evidence: [Observation; 4],
}

fn attention_fixture(variant: AttentionVariant) -> AttentionFixture {
    let recorded = |source: &str, session, turn: &str, title, state, project, minutes| {
        let mut row = task(session, title, state, project, minutes);
        row.harness_id = source.into();
        row.turn_id = Some(turn.into());
        row.history_identity = Some("h-dd0396".into());
        row
    };
    let mut billing = recorded(
        BILLING_SOURCE,
        BILLING_SESSION,
        "t-b7314f",
        "Invoice rounding",
        "waiting",
        "/work/billing",
        4,
    );
    record_request(&mut billing, "codex_approval_request", APPROVAL_EVENT, true);
    billing.pending_requests[0].command = Some("cargo test -p billing".into());
    if matches!(variant, AttentionVariant::TwoRequestsInTurn) {
        record_request(&mut billing, "codex_approval_request", "e-857d82", false);
    }

    let parent = recorded(
        CLI_SOURCE,
        "s-d379e8",
        "t-a10ef3",
        "Release notes",
        "idle",
        "/work/cli",
        2,
    );
    let mut cli = recorded(
        CLI_SOURCE,
        "s-1a35e9",
        "t-1c9eb6",
        "Changelog",
        "waiting",
        "/work/cli",
        1,
    );
    cli.parent_session_id = Some(parent.session_id.clone());
    cli.relationship_kind = Some(RelationshipKind::Delegated);
    cli.worker_id = Some("w-7142ce".into());
    record_request(&mut cli, "kiro_interaction_pending", INPUT_EVENT, false);

    let mut web = recorded(
        WEB_SOURCE,
        "s-c18701",
        "t-a424ed",
        "Route cleanup",
        "completed",
        "/work/web",
        2,
    );
    web.native_context = Some(Box::new(NativeSessionContext {
        last_activity: Some("Edited src/routes.rs".into()),
        ..NativeSessionContext::default()
    }));
    let mut docs = recorded(
        DOCS_SOURCE,
        "s-86b4ab",
        "t-25fb26",
        "Install guide",
        "running",
        "/work/docs",
        0,
    );
    docs.native_context = Some(Box::new(NativeSessionContext {
        last_activity: Some("Reading README.md".into()),
        ..NativeSessionContext::default()
    }));

    let observation =
        |row: &RecordedSession, event: &str, operation: Option<&str>, before: u64, kind| {
            let mut identity = ObservationIdentity::session(row.session_id.as_str());
            identity.turn_id.clone_from(&row.turn_id);
            identity.worker_id.clone_from(&row.worker_id);
            identity.operation_id = operation.map(str::to_owned);
            Observation {
                harness_id: ExtensionId::parse(row.harness_id.as_str()).unwrap(),
                identity,
                event_id: event.into(),
                revision: 0,
                observed_at_unix_ns: row.updated_at_unix_ns - before,
                kind,
            }
        };
    let evidence = [
        observation(
            &web,
            "e-a73fdc",
            Some("o-42837a"),
            20_000_000_000,
            ObservationKind::Check {
                category: "test".into(),
                result: "passed".into(),
            },
        ),
        observation(
            &web,
            "e-d89821",
            Some("o-703daa"),
            10_000_000_000,
            ObservationKind::FileChange(FileChange {
                files: 1,
                digest: "5c92e17add8a01f63d957b32b5cd8240f898fb3231af8157bf45126a99caa13e".into(),
            }),
        ),
        observation(
            &web,
            "e-2c61a9",
            None,
            0,
            ObservationKind::Lifecycle {
                state: "completed".into(),
                reason_code: None,
            },
        ),
        observation(
            &docs,
            "e-c83884",
            Some("o-a2f447"),
            0,
            ObservationKind::Tool {
                category: "read".into(),
                result: "success".into(),
                operation: None,
            },
        ),
    ];
    web.home_evidence.review = Some(Box::new(HomeReview {
        turn: RecordedTurn {
            harness_id: web.harness_id.clone(),
            session_id: web.session_id.clone(),
            turn_id: web.turn_id.clone().unwrap(),
            worker_id: None,
            snapshot_id: web.snapshot_id,
            observed_at_unix_ns: evidence[2].observed_at_unix_ns,
            lifecycle: Some(("completed".into(), None)),
        },
        changed_at_unix_ns: evidence[2].observed_at_unix_ns,
        summary: Some("1 file edit recorded after the test passed".into()),
    }));
    docs.home_evidence.working_at_unix_ns = Some(evidence[3].observed_at_unix_ns);
    let mut sessions = vec![billing, parent, cli, web, docs];
    if matches!(variant, AttentionVariant::SameNamedWorkers) {
        let source = "harness.kiro.0a698baac103741c4b779cea221493e3";
        let other_parent = recorded(
            source,
            "s-10a8c5",
            "t-cd64a8",
            "Upgrade notes",
            "idle",
            "/work/cli",
            2,
        );
        let mut other_worker = recorded(
            source,
            "s-b34a85",
            "t-475fb3",
            "Changelog",
            "waiting",
            "/work/cli",
            1,
        );
        other_worker.parent_session_id = Some(other_parent.session_id.clone());
        other_worker.relationship_kind = Some(RelationshipKind::Delegated);
        other_worker.worker_id = Some("w-ee18ea".into());
        record_request(
            &mut other_worker,
            "kiro_interaction_pending",
            "e-523610",
            false,
        );
        sessions.extend([other_parent, other_worker]);
    }
    AttentionFixture {
        catalog: SessionCatalog {
            sessions,
            older: None,
            request_continuation: None,
            local_history_file: None,
            notice: None,
            local_day: 1..u64::MAX,
        },
        evidence,
    }
}

impl AttentionFixture {
    fn metadata_only(mut self) -> Self {
        self.catalog.sessions[0].pending_requests[0].command = None;
        self
    }
}

#[test]
fn command_center_attention_fixture_keeps_exact_request_and_evidence_identities() {
    let full = attention_fixture(AttentionVariant::Base);
    let mut expected_approval = full.catalog.sessions[0].pending_requests[0].clone();
    assert_eq!(
        expected_approval.command.take().as_deref(),
        Some("cargo test -p billing")
    );
    let metadata_only = full.metadata_only();
    let [billing, parent, cli, web, docs] = metadata_only.catalog.sessions.as_slice() else {
        panic!("expected four tasks and the recorded Kiro parent");
    };
    let [approval] = billing.pending_requests.as_slice() else {
        panic!("expected one approval");
    };
    let [input] = cli.pending_requests.as_slice() else {
        panic!("expected one input request");
    };
    assert_eq!(approval, &expected_approval);
    assert_eq!(
        (approval.event_id.as_str(), input.event_id.as_str()),
        (APPROVAL_EVENT, INPUT_EVENT)
    );
    assert_eq!(
        approval.owner,
        WorkAnchor {
            source: BILLING_SOURCE.into(),
            session: BILLING_SESSION.into(),
            worker: None,
            turn: Some("t-b7314f".into()),
        }
    );
    assert_eq!(
        input.owner,
        WorkAnchor {
            source: CLI_SOURCE.into(),
            session: "s-1a35e9".into(),
            worker: Some("w-7142ce".into()),
            turn: Some("t-1c9eb6".into()),
        }
    );
    assert_eq!(cli.parent_session_id.as_ref(), Some(&parent.session_id));
    assert_eq!(cli.relationship_kind, Some(RelationshipKind::Delegated));
    assert!(approval.timestamp < input.timestamp);
    for (request, owner) in [(approval, billing), (input, cli)] {
        assert_eq!(request.proof.snapshot_id, owner.snapshot_id);
        assert_eq!(request.proof.history_identity, owner.history_identity);
    }
    assert!(web.pending_requests.is_empty() && docs.pending_requests.is_empty());
    assert_eq!(docs.state.as_deref(), Some("running"));

    let [check, edit, completed, read] = &metadata_only.evidence;
    for (event, row, event_id) in [
        (check, web, "e-a73fdc"),
        (edit, web, "e-d89821"),
        (completed, web, "e-2c61a9"),
        (read, docs, "e-c83884"),
    ] {
        assert_eq!(event.harness_id.as_str(), row.harness_id);
        assert_eq!(event.identity.session_id.as_ref(), Some(&row.session_id));
        assert_eq!(event.identity.turn_id, row.turn_id);
        assert_eq!(event.identity.worker_id, row.worker_id);
        assert_eq!((event.event_id.as_str(), event.revision), (event_id, 0));
    }
    assert!(matches!(&check.kind, ObservationKind::Check { result, .. } if result == "passed"));
    assert!(matches!(&edit.kind, ObservationKind::FileChange(change) if change.is_valid()));
    assert!(
        matches!(&completed.kind, ObservationKind::Lifecycle { state, .. } if state == "completed")
    );
    assert!(matches!(&read.kind, ObservationKind::Tool { category, .. } if category == "read"));
    assert_ne!(check.identity.operation_id, edit.identity.operation_id);
    assert!(check.observed_at_unix_ns < edit.observed_at_unix_ns);
    assert!(edit.observed_at_unix_ns < completed.observed_at_unix_ns);
}

#[test]
fn command_center_attention_fixture_distinguishes_same_turn_requests() {
    let demo = attention_fixture(AttentionVariant::TwoRequestsInTurn);
    let [first, second] = demo.catalog.sessions[0].pending_requests.as_slice() else {
        panic!("expected two requests in the billing turn");
    };
    assert_eq!(first.owner, second.owner);
    assert_eq!(first.proof, second.proof);
    assert_eq!(first.timestamp, second.timestamp);
    assert_eq!(
        (first.event_id.as_str(), second.event_id.as_str()),
        (APPROVAL_EVENT, "e-857d82")
    );
    assert!(first.seen && !second.seen);
}

#[test]
fn command_center_attention_fixture_keeps_same_named_workers_distinct_on_refresh() {
    let mut catalog = attention_fixture(AttentionVariant::SameNamedWorkers).catalog;
    let workers = catalog
        .sessions
        .iter()
        .filter(|row| row.worker_id.is_some())
        .collect::<Vec<_>>();
    let [first, second] = workers.as_slice() else {
        panic!("expected two delegated workers");
    };
    assert_eq!(first.display_name(), second.display_name());
    assert_eq!(first.provider_label(), second.provider_label());
    assert_ne!(first.parent_session_id, second.parent_session_id);
    let first = first.pending_requests[0].clone();
    let second = second.pending_requests[0].clone();
    assert_ne!(first.owner.source, second.owner.source);
    assert_ne!(first.owner.session, second.owner.session);
    assert_ne!(first.owner.worker, second.owner.worker);
    assert_ne!(first.owner.turn, second.owner.turn);
    assert_ne!(first.event_id, second.event_id);

    let mut agents = AgentList {
        flat: true,
        ..AgentList::default()
    };
    agents.update(catalog.clone());
    assert_eq!(
        agents.catalog_labels.request_context(&first.owner),
        "Kiro · Release notes › Changelog"
    );
    assert_eq!(
        agents.catalog_labels.request_context(&second.owner),
        "Kiro · Upgrade notes › Changelog"
    );
    let key = (second.owner.source.clone(), second.owner.session.clone());
    agents.apply_filters(Some(&key));
    assert_eq!(
        agents.current().unwrap().pending_requests.as_slice(),
        std::slice::from_ref(&second)
    );
    let selected_before = agents.selection.selected();
    let first_session = first.owner.session.clone();
    let first_worker = catalog
        .sessions
        .iter_mut()
        .find(|row| row.session_id == first_session)
        .unwrap();
    first_worker.updated_at_unix_ns = second.timestamp + 1;
    first_worker.task_title = Some("History".into());
    catalog.sessions.reverse();
    assert!(!agents.update(catalog));
    assert_ne!(agents.selection.selected(), selected_before);
    assert_eq!(
        agents.current().unwrap().pending_requests.as_slice(),
        std::slice::from_ref(&second)
    );
    assert_eq!(
        agents.catalog_labels.request_context(&first.owner),
        "Kiro · Release notes › History"
    );
    assert_eq!(
        agents.catalog_labels.request_context(&second.owner),
        "Kiro · Upgrade notes › Changelog"
    );
}

#[test]
fn command_center_labels_keep_tied_worker_numbers_when_reordered_or_paged() {
    let mut catalog = attention_fixture(AttentionVariant::SameNamedWorkers).catalog;
    catalog.sessions.retain(|row| row.worker_id.is_some());
    for row in &mut catalog.sessions {
        row.parent_session_id = None;
        row.updated_at_unix_ns = 0;
    }
    let context = |agents: &AgentList, row: &RecordedSession| {
        agents
            .catalog_labels
            .request_context(&row.pending_requests[0].owner)
    };
    let mut agents = AgentList::default();
    agents.update(catalog.clone());
    let [a, b] = catalog.sessions.as_slice() else {
        panic!("two workers")
    };
    let a_label = context(&agents, a);
    let b_label = context(&agents, b);
    assert_ne!(a_label, b_label);
    for label in [&a_label, &b_label] {
        assert!(label.starts_with("Kiro · Changelog · Worker "), "{label}");
    }
    let mut single_page = catalog.clone();
    single_page.sessions.remove(0);
    agents.update(single_page);
    assert_eq!(context(&agents, b), b_label);
    let (a, b) = (a.clone(), b.clone());
    catalog.sessions.reverse();
    agents.update(catalog);
    assert_eq!(context(&agents, &a), a_label);
    assert_eq!(context(&agents, &b), b_label);
}

#[test]
fn unnamed_sessions_use_stable_numbers_not_activity_timestamps_as_titles() {
    let mut first = super::tests::session("harness.pi", "opaque-a", "running", None);
    first.project_origin = Some(ProjectOrigin::NativeRecordedWorkspace);
    first.project_path = Some("/work/storefront".into());
    let mut next = first.clone();
    next.session_id = "opaque-b".into();
    next.updated_at_unix_ns = first.updated_at_unix_ns + 2_000_000_000;
    let mut labels = command_center::CatalogLabels::default();
    labels.update(&[next.clone(), first.clone()]);
    assert_eq!(labels.session_name(&first), "Pi session 1 · storefront");
    assert_eq!(labels.session_name(&next), "Pi session 2 · storefront");
    labels.update(std::slice::from_ref(&next));
    assert_eq!(labels.session_name(&next), "Pi session 2 · storefront");
}

#[test]
fn command_center_labels_enrich_only_the_exact_owner_and_reject_machine_names() {
    let mut catalog = attention_fixture(AttentionVariant::Base).catalog;
    let owner = catalog.sessions[0].pending_requests[0].owner.clone();
    let mut labels = command_center::CatalogLabels::default();
    assert_eq!(labels.request_context(&owner), "Codex session");
    let billing = &mut catalog.sessions[0];
    let title = billing.task_title.take();
    billing.native_context = Some(Box::new(NativeSessionContext {
        agent_name: Some("e5e8bc96-7dce-4ee0-8ec4-668811b47f75".into()),
        ..NativeSessionContext::default()
    }));
    let mut different_owner = owner.clone();
    different_owner.source = "fixture.61c2".into();
    let mut different_row = billing.clone();
    different_row.harness_id.clone_from(&different_owner.source);
    different_row.task_title = Some("Another task".into());
    different_row.provider_display_name = Some("Independent Reader".into());
    labels.update(std::slice::from_ref(billing));
    assert_eq!(
        labels.request_context(&owner),
        "Codex · Codex session · billing"
    );
    assert_eq!(labels.request_context(&different_owner), "Agent session");
    billing.task_title = title;
    catalog.sessions.push(different_row);
    labels.update(&catalog.sessions);
    assert_eq!(labels.request_context(&owner), "Codex · Invoice rounding");
    let exact = labels
        .exact_owner(&owner.source, &owner.session, owner.worker.as_deref())
        .unwrap();
    assert_eq!(exact.name, "Invoice rounding");
    assert_eq!(exact.project, Some("billing"));
    assert_eq!(exact.runtime, "Codex");
    assert_eq!(
        labels
            .evidence_owner(&owner.source, Some(&owner.session), owner.worker.as_deref())
            .1,
        "Codex · billing"
    );
    assert_eq!(
        labels.request_context(&different_owner),
        "Independent Reader · Another task"
    );
    different_owner.worker = Some("x-ca23".into());
    assert!(
        labels
            .exact_owner(
                &different_owner.source,
                &different_owner.session,
                different_owner.worker.as_deref(),
            )
            .is_none()
    );
    assert_eq!(
        labels.request_context(&different_owner),
        "Independent Reader worker"
    );
}

#[test]
fn command_center_home_projects_exact_waits_independently_of_roster_filtering() {
    use command_center::{HomeRow, HomeSections, RequestCoverage};
    let mut agents = AgentList::default();
    let mut catalog = attention_fixture(AttentionVariant::TwoRequestsInTurn).catalog;
    catalog.sessions[0].pending_requests[1].timestamp = 0;
    catalog.sessions[0].state = Some("running".into());
    catalog.sessions[0].home_evidence.working_at_unix_ns = Some(123);
    catalog.sessions[2].pending_status_known = false;
    catalog.notice = Some("Pending request coverage is partial".into());
    agents.update(catalog);
    assert!(
        agents.visible.iter().any(|row| row.index == 2),
        "delegated workers are available in All agents"
    );
    let home = HomeSections::from_catalog(agents.catalog.as_ref());
    assert_eq!(home.request_coverage, RequestCoverage::Incomplete);
    assert_eq!(
        home.needs_you,
        [
            HomeRow::Request {
                session: 0,
                request: 0
            },
            HomeRow::Request {
                session: 2,
                request: 0
            },
            HomeRow::Request {
                session: 0,
                request: 1
            }
        ]
    );
    assert_eq!(home.for_review, [HomeRow::Review { session: 3 }]);
    assert_eq!(home.working, [HomeRow::Working { session: 4 }]);
    assert_eq!(home.rows().next(), Some(HomeRow::Working { session: 4 }));
    assert_eq!(home.rows().count(), 5);
}

fn render_home(
    width: u16,
    height: u16,
    agents: &AgentList,
    selected: usize,
    offset: &mut usize,
    source: &str,
) -> Buffer {
    let sections = command_center::HomeSections::from_catalog(agents.catalog.as_ref());
    render_frame(width, height, |frame| {
        command_center::home::draw(
            frame,
            command_center::home::Presentation {
                agents,
                sections: &sections,
                selected,
                offset,
                source,
                message: None,
            },
            &mut navigation::Pointer::default(),
        );
    })
}

#[test]
fn command_center_pinned_frames_keep_home_readable() {
    let mut agents = AgentList::default();
    agents.update(attention_fixture(AttentionVariant::Base).catalog);
    for (width, height, wide) in [
        (120, 32, true),
        (120, 31, false),
        (119, 32, false),
        (80, 24, false),
        (60, 18, false),
    ] {
        let buffer = render_home(width, height, &agents, 0, &mut 0, "Live");
        let rows = glyph_lines(&buffer);
        let text = rows.join("\n");
        assert_eq!(buffer.area, Rect::new(0, 0, width, height));
        assert!(rows[0].contains("Agenturm  Agents") && rows[0].contains(crate::VERSION_BADGE));
        assert!(rows[0].ends_with("Live"));
        assert!(rows[1].starts_with("Working"));
        assert!(rows[2].starts_with("› Reading README.md"));
        assert!(rows[3].contains("docs · Claude Code · Install guide"));
        assert!(rows[4].starts_with("      ") && rows[5].starts_with("Needs you"));
        assert!(rows[6].starts_with("  Approve cargo test -p billing"));
        assert!(rows[7].starts_with("  billing · Codex · Invoice rounding"));
        assert!(rows[8].starts_with("  Input requested"));
        assert!(rows[9].starts_with("  cli · Kiro · Release notes › Changelog"));
        assert!(rows[10].starts_with("      ") && rows[11].starts_with("For review"));
        assert!(rows[13].contains("web · Pi · Route cleanup"));
        assert_eq!(
            text.matches('›').count(),
            2,
            "one marker and one breadcrumb"
        );
        assert_eq!(text.matches("Enter inspect").count(), 1);
        assert!(rows.last().unwrap().contains("Enter inspect"));
        for hidden in [
            "1 Agents",
            APPROVAL_EVENT,
            INPUT_EVENT,
            BILLING_SESSION,
            BILLING_SOURCE,
            "t-b7314f",
        ] {
            assert!(!text.contains(hidden), "unexpected text: {hidden}");
        }
        let right = if wide { 65 } else { width };
        assert_eq!(buffer[(right - 1, 6)].symbol(), "m", "right-aligned age");
        for y in 1..height - 1 {
            assert_eq!(rows[y as usize].contains('│'), wide);
            if wide {
                assert_eq!(buffer[(65, y)].symbol(), "│");
            }
        }
        if wide {
            let request = render_home(width, height, &agents, 1, &mut 0, "Live");
            let request_rows = glyph_lines(&request);
            assert!(request_rows[6].starts_with("› Approve cargo test -p billing"));
            assert_eq!(
                request_rows.join("\n").matches("Selected request").count(),
                1
            );
            assert!(request_rows[4].split_once('│').unwrap().1.trim().is_empty());
            assert!(request_rows[5].contains("Command    cargo test -p billing"));
        }
        if colors() {
            assert_eq!(buffer[(0, 2)].bg, theme::palette().cursor);
            assert_eq!(buffer[(right - 1, 3)].bg, theme::palette().cursor);
            assert!(buffer[(2, 2)].modifier.contains(Modifier::BOLD));
            assert!(!buffer[(2, 3)].modifier.contains(Modifier::BOLD));
            assert_ne!(buffer[(0, 4)].bg, buffer[(0, 2)].bg);
        } else {
            assert!(
                buffer
                    .content()
                    .iter()
                    .all(|cell| cell.fg == Color::Reset && cell.bg == Color::Reset)
            );
            assert!(buffer[(0, 2)].modifier.contains(Modifier::REVERSED));
            assert!(buffer[(right - 1, 3)].modifier.contains(Modifier::REVERSED));
        }
        capture("home", &buffer);
    }
}

#[test]
fn command_center_pinned_frames_keep_home_unicode_and_metadata_truthful() {
    let command = format!(
        "cargo test -p 請求 e\u{301} {} 終",
        "--test integration ".repeat(6)
    );
    for (width, height) in [(120, 32), (80, 24), (60, 18)] {
        let mut fixture = attention_fixture(AttentionVariant::Base);
        fixture.catalog.sessions[0].pending_requests[0].command = Some(command.clone().into());
        let mut agents = AgentList::default();
        agents.update(fixture.catalog);
        let buffer = render_home(width, height, &agents, 1, &mut 0, "Archive");
        let rows = glyph_lines(&buffer);
        assert!(rows[0].ends_with("Archive"));
        assert!(rows[6].starts_with("› Approve cargo test -p 請求 e\u{301} "));
        assert!(rows[6].contains('…'));
        assert_eq!(buffer[(24, 6)].symbol(), "請");
        assert_eq!(buffer[(26, 6)].symbol(), "求");
        assert_eq!(buffer[(29, 6)].symbol(), "e\u{301}");
        assert_eq!(rows.iter().any(|row| row.contains('終')), width == 120);
        assert!(rows.last().unwrap().contains("Enter inspect"));
        capture("home-long-command", &buffer);

        agents.update(
            attention_fixture(AttentionVariant::Base)
                .metadata_only()
                .catalog,
        );
        let buffer = render_home(width, height, &agents, 1, &mut 0, "Live");
        let rows = glyph_lines(&buffer);
        assert!(rows[6].starts_with("› Approval requested"));
        assert!(
            !rows
                .iter()
                .any(|row| row.contains("cargo test") || row.contains("Command"))
        );
        capture("home-metadata-only", &buffer);
    }
}

#[test]
fn command_center_home_frame_keeps_whole_rows_in_view_when_scrolling() {
    let mut catalog = attention_fixture(AttentionVariant::Base).catalog;
    for n in 0..8 {
        record_request(
            &mut catalog.sessions[0],
            "approval",
            &format!("extra-{n}"),
            false,
        );
    }
    let mut agents = AgentList::default();
    agents.update(catalog);
    let mut offset = 0;
    let buffer = render_home(60, 18, &agents, 11, &mut offset, "Live");
    assert!(offset > 0);
    let rows = glyph_lines(&buffer);
    let focused = rows.iter().position(|row| row.starts_with('›')).unwrap();
    assert!(rows[focused].contains("file edit recorded after the test passed"));
    assert!(rows[focused + 1].contains("Route cleanup"));
    assert!(focused + 1 < rows.len() - 1);
    let buffer = render_home(60, 18, &agents, 0, &mut offset, "Live");
    assert_eq!(offset, 0);
    assert!(glyph_lines(&buffer)[2].starts_with("› Reading README.md"));
}

#[test]
fn command_center_home_frame_distinguishes_coverage_and_resize_notice() {
    let mut agents = AgentList::default();
    let render = |agents: &AgentList| glyph_lines(&render_home(60, 18, agents, 0, &mut 0, "Live"));
    assert!(render(&agents)[1].starts_with("Checking requests"));
    let mut catalog = attention_fixture(AttentionVariant::Base).catalog;
    for session in &mut catalog.sessions {
        session.pending_requests.clear();
    }
    agents.update(catalog.clone());
    assert!(render(&agents)[1].starts_with("Working"));
    assert!(render(&agents)[16].starts_with("No open requests"));
    catalog.sessions[0].pending_status_known = false;
    agents.update(catalog.clone());
    assert!(render(&agents)[16].starts_with("Request history incomplete"));
    catalog.sessions.clear();
    agents.update(catalog);
    assert!(render(&agents)[1].starts_with("No sessions discovered"));
    let buffer = render_home(59, 18, &agents, 0, &mut 0, "Live");
    assert!(
        lines(&buffer)
            .join("\n")
            .contains("Terminal too small · need 60×18")
    );
}

#[test]
fn command_center_home_requires_material_review_and_proven_work() {
    use command_center::{HomeRow, HomeSections, RequestCoverage};
    let mut catalog = attention_fixture(AttentionVariant::Base).catalog;
    let changed = catalog.sessions[3]
        .home_evidence
        .review
        .as_ref()
        .unwrap()
        .changed_at_unix_ns;
    catalog.local_day.start = changed;
    let mut old = catalog.sessions[3].clone();
    old.session_id = "s-14a".into();
    let old_review = old.home_evidence.review.as_mut().unwrap();
    old_review.turn.session_id = old.session_id.clone();
    old_review.changed_at_unix_ns = changed - 1;
    old_review.turn.lifecycle = Some(("failed".into(), None));
    old.state = Some("failed".into());
    let mut quiet = catalog.sessions[4].clone();
    quiet.session_id = "s-04a".into();
    quiet.home_evidence.working_at_unix_ns = None;
    let mut stale = catalog.sessions[4].clone();
    stale.session_id = "s-stale".into();
    stale.updated_at_unix_ns -= 3 * 60 * 60 * 1_000_000_000;
    catalog.sessions.extend([old, quiet, stale]);
    let home = HomeSections::from_catalog(Some(&catalog));
    assert_eq!(home.request_coverage, RequestCoverage::Known);
    assert_eq!(home.for_review, [HomeRow::Review { session: 3 }]);
    assert_eq!(home.working, [HomeRow::Working { session: 4 }]);
    catalog.sessions[3].reviewed = true;
    assert!(
        HomeSections::from_catalog(Some(&catalog))
            .for_review
            .is_empty()
    );
    assert_eq!(
        HomeSections::from_catalog(None).request_coverage,
        RequestCoverage::Checking
    );
    catalog.sessions.clear();
    assert_eq!(
        HomeSections::from_catalog(Some(&catalog)).request_coverage,
        RequestCoverage::EmptyCatalog
    );
}

#[test]
fn command_center_ordinary_views_do_not_echo_fixture_keys() {
    let AttentionFixture {
        mut catalog,
        evidence,
        ..
    } = attention_fixture(AttentionVariant::Base);
    let ObservationKind::FileChange(change) = &evidence[1].kind else {
        panic!("expected a recorded edit")
    };
    let digest = &change.digest;
    let billing = &mut catalog.sessions[0];
    billing.pending_requests[0].owner.worker = Some(BILLING_SESSION.into());
    billing.pending_requests[0].reason = digest.clone();
    let web = &mut catalog.sessions[3];
    web.state = Some("failed".into());
    web.reason = Some(digest.clone());
    let mut agents = AgentList {
        flat: true,
        grouping: command_center::Grouping::Source,
        ..AgentList::default()
    };
    agents.update(catalog);
    for (width, height) in [(120, 32), (80, 24), (60, 18)] {
        let text = lines(&render(&mut agents, width, height, false, None)).join("\n");
        for private in [BILLING_SOURCE, BILLING_SESSION, digest.as_str()] {
            assert!(!text.contains(private), "{width}: {text}");
        }
        assert!(text.contains("Invoice rounding"), "{width}: {text}");
        assert!(
            text.contains("Approval") || text.contains("Input") || text.contains("Request"),
            "{width}: {text}"
        );
    }
}

#[test]
fn attention_demo_rows_name_codex_approval_kiro_input_and_quiet_activity() {
    // The legacy roster folds delegated workers. Use All agents' flat view
    // to check both requests without changing the fixture's recorded ancestry.
    let mut agents = AgentList {
        flat: true,
        ..AgentList::default()
    };
    agents.update(
        attention_fixture(AttentionVariant::Base)
            .metadata_only()
            .catalog,
    );
    let text = lines(&render(&mut agents, 120, 32, false, None)).join("\n");
    for expected in [
        "Invoice rounding",
        "Approval",
        "Changelog",
        "Input",
        "Route cleanup",
        "Install guide",
        "Working",
        "Needs attention 2",
        "NEEDS ATTENTION",
        "COMPLETED",
    ] {
        assert!(text.contains(expected), "missing {expected}:\n{text}");
    }
    assert!(
        !text.contains("Needs you · Install guide"),
        "quiet activity is not an attention request"
    );
}

#[test]
fn command_center_navigation_is_one_row_and_preserves_task_screen_budget() {
    for (width, height) in [(120, 32), (80, 24), (60, 18)] {
        let mut agents = fixture();
        let rendered = lines(&render(&mut agents, width, height, false, None));
        let navigation = &rendered[1];
        assert!(
            navigation.contains("1 Agents")
                && navigation.contains("2 Activity")
                && navigation.contains("I Inspect"),
            "primary navigation remains discoverable at {width}×{height}: {navigation}"
        );
        for secondary in ["3 MCP", "4 Traces", "5 Host", "6 Metrics", "7 Find"] {
            assert!(
                !navigation.contains(secondary),
                "secondary destination {secondary} stays behind Inspect at {width}×{height}: {navigation}"
            );
        }
        assert!(
            !navigation.contains("╭") && !navigation.contains("╰"),
            "navigation is a single flat row, not a nested panel"
        );
        assert!(
            rendered[4].contains("NEEDS ATTENTION"),
            "outcome list begins at row 5 after the one-row navigation: {width}×{height}\n{}",
            rendered.join("\n")
        );
    }

    let mut agents = fixture();
    let rendered = lines(&render(&mut agents, 80, 24, false, None)).join("\n");
    for task in [
        "Implement agent tool hierarchy",
        "Repair prompt history",
        "Publish native bundle",
        "Investigate timeout regression",
        "Prepare API integration",
    ] {
        assert!(
            rendered.contains(task),
            "compact task list lost {task}:\n{rendered}"
        );
    }
}

#[test]
fn command_center_pinned_frames_distinguish_loading_empty_and_failure() {
    for (width, height) in [(80, 24), (60, 18)] {
        for (name, loaded, pending, message, expected) in [
            ("loading", false, true, None, "Loading session evidence"),
            ("empty", true, false, None, "No sessions collected yet"),
            (
                "unavailable",
                false,
                false,
                Some("Receiver disconnected"),
                "Session history unavailable",
            ),
        ] {
            let mut agents = AgentList::default();
            if loaded {
                agents.update(SessionCatalog {
                    sessions: vec![],
                    older: None,
                    request_continuation: None,
                    local_history_file: None,
                    notice: None,
                    local_day: 1..u64::MAX,
                });
            }
            let buffer = render(&mut agents, width, height, pending, message);
            let text = lines(&buffer).join("\n");
            assert!(text.contains(expected), "{width}×{height}: {name}\n{text}");
            if let Some(message) = message {
                assert!(text.contains(message), "collection failures remain visible");
            }
            capture(name, &buffer);
        }
        let mut agents = fixture();
        let buffer = render(
            &mut agents,
            width,
            height,
            false,
            Some(
                "2 source failures · 0 collection failures\nFull diagnostics remain available in help.",
            ),
        );
        let text = lines(&buffer).join("\n");
        assert!(text.contains("2 source failures"));
        assert!(text.contains("? details"));
        assert!(
            text.contains("Implement agent tool"),
            "partial collection retains usable history"
        );
        capture("partial", &buffer);
    }
}

#[test]
fn command_center_pinned_frames_preserve_unicode_graphemes_when_filtered() {
    for (width, height) in [(120, 32), (80, 24), (60, 18)] {
        let mut agents = fixture();
        agents.search = "Cafe\u{301}".into();
        agents.apply_filters(None);
        assert_eq!(agents.visible.len(), 1);
        let selected = session_key(agents.current().unwrap());
        let buffer = render(&mut agents, width, height, false, None);
        for symbol in ["修", "复", "重", "试", "e\u{301}", "👩‍💻"] {
            assert!(
                buffer.content().iter().any(|cell| cell.symbol() == symbol),
                "{width}×{height}: the grapheme {symbol} remains intact"
            );
        }
        assert_eq!(session_key(agents.current().unwrap()), selected);
        assert!(
            lines(&buffer).join("\n").contains("/  Cafe"),
            "active search stays visible at every width"
        );
        capture("unicode-search", &buffer);
    }
}

#[test]
fn command_center_pinned_frames_single_provider_avoids_repeated_boilerplate() {
    for (width, height) in [(160, 40), (120, 32), (120, 24), (80, 24), (60, 18)] {
        let mut agents = fixture();
        let mut catalog = agents.catalog.take().unwrap();
        for row in &mut catalog.sessions {
            row.harness_id = "harness.codex".into();
        }
        agents.update(catalog);
        let buffer = render(&mut agents, width, height, false, None);
        let text = lines(&buffer).join("\n");
        assert!(
            agents
                .catalog
                .as_ref()
                .unwrap()
                .sessions
                .iter()
                .all(|row| row.provider_label() == "Codex"),
            "provider identity remains precise without repeating it on every row"
        );
        assert!(
            text.matches("Codex").count() <= 1,
            "{width}×{height}: single provider is not repeated beneath every task\n{text}"
        );
        assert!(
            text.contains("Implement agent tool hierarchy"),
            "the roster keeps the selected task visible"
        );
        assert!(text.contains("AGENTURM"), "{text}");
        capture("tasks-single-provider", &buffer);
    }
}

#[test]
fn duplicate_saved_tasks_show_project_runtime_and_confirm_same_owner_in_from_to() {
    use crate::workbench::{WorkResult, Workbench};
    use crate::{TaskEntry, WorkAnchor};

    let mut pi = task(
        "shared-session",
        "Checkout review",
        "completed",
        "/work/payments-web",
        2,
    );
    pi.harness_id = "harness.pi.fixture".into();
    pi.provider_display_name = Some("Pi".into());
    let mut claude = task(
        "shared-session",
        "Checkout review",
        "completed",
        "/work/payments-api",
        1,
    );
    claude.harness_id = "harness.claude.fixture".into();
    claude.provider_display_name = Some("Claude Code".into());
    let mut labels = command_center::CatalogLabels::default();
    labels.update(&[pi.clone(), claude.clone()]);

    let mut work = Workbench::new(
        WorkResult::Tasks {
            items: vec![
                TaskEntry {
                    id: 1,
                    revision: 1,
                    anchor: Some(WorkAnchor::from(&pi)),
                    title: "Checkout review with a deliberately long title that must not hide the owner".into(),
                    note: String::new(),
                    completed: false,
                    workspace_directory: Some("/work/payments-web".into()),
                },
                TaskEntry {
                    id: 2,
                    revision: 1,
                    anchor: Some(WorkAnchor::from(&claude)),
                    title: "Checkout review with a deliberately long title that must not hide the owner".into(),
                    note: String::new(),
                    completed: false,
                    workspace_directory: Some("/work/payments-api".into()),
                },
            ],
            older: None,
        },
        Some(WorkAnchor::from(&claude)),
    );
    let render_with =
        |work: &mut Workbench, width: u16, height: u16, labels: &command_center::CatalogLabels| {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| work.draw(frame, frame.area(), false, None, labels))
                .unwrap();
            terminal.backend().to_string()
        };
    let render = |work: &mut Workbench| render_with(work, 80, 24, &labels);
    for (width, height, current_labels) in [
        (80, 24, &labels),
        (60, 18, &labels),
        (60, 18, &command_center::CatalogLabels::default()),
    ] {
        let list = render_with(&mut work, width, height, current_labels);
        assert!(list.contains("Checkout review"), "{width}×{height}: {list}");
        assert!(
            list.lines().any(|line| line.contains("payments-web · Pi")),
            "{width}×{height}: {list}"
        );
        assert!(
            list.lines()
                .any(|line| line.contains("payments-api · Claude Code")),
            "{width}×{height}: {list}"
        );
    }
    work.key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char('h'),
        crossterm::event::KeyModifiers::NONE,
    ));
    let draft = render(&mut work);
    assert!(draft.contains("New handoff"), "{draft}");
    assert!(
        draft.contains("From  Pi · Checkout review · payments-web"),
        "{draft}"
    );
    assert!(
        draft.contains("To    Claude Code · Checkout review · payments-api"),
        "{draft}"
    );
}

#[test]
fn saved_handoff_rows_details_and_edit_keep_project_fallback_without_catalog() {
    use crate::workbench::{WorkResult, Workbench};
    use crate::{HandoffEntry, WorkAnchor};

    let mut work = Workbench::new(
        WorkResult::Handoffs {
            items: vec![HandoffEntry {
                id: 1,
                from: WorkAnchor {
                    source: "harness.pi.fixture".into(),
                    session: "from-session".into(),
                    worker: None,
                    turn: None,
                },
                to: WorkAnchor {
                    source: "harness.pi.fixture".into(),
                    session: "to-session".into(),
                    worker: None,
                    turn: None,
                },
                from_project: Some("payments-web".into()),
                to_project: Some("payments-api".into()),
                note: "Handoff note".into(),
            }],
            older: None,
        },
        None,
    );
    let labels = command_center::CatalogLabels::default();
    let render = |work: &mut Workbench| {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| work.draw(frame, frame.area(), false, None, &labels))
            .unwrap();
        terminal.backend().to_string()
    };
    let list = render(&mut work);
    assert!(
        list.contains("payments-web") && list.contains("payments-api"),
        "{list}"
    );
    assert!(list.contains("From  Pi session · payments-web"), "{list}");
    assert!(list.contains("To    Pi session · payments-api"), "{list}");
    work.key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char('e'),
        crossterm::event::KeyModifiers::NONE,
    ));
    let draft = render(&mut work);
    assert!(draft.contains("From  Pi session · payments-web"), "{draft}");
    assert!(draft.contains("To    Pi session · payments-api"), "{draft}");
}

#[test]
fn provider_labels_preserve_configured_names_and_otlp() {
    assert_eq!(
        crate::provider_label_for_source("harness.claude", None),
        "Claude Code"
    );
    assert_eq!(
        crate::provider_label_for_source("harness.reader", Some("Independent Reader")),
        "Independent Reader"
    );
    assert_eq!(
        crate::provider_label_for_source("otlp.fixture", None),
        "OTLP"
    );
    assert_eq!(
        crate::provider_label_for_source("otlp.fixture", Some("Collector")),
        "Collector"
    );
}
