//! Reproducible, public-metadata-only visual fixtures for the command center.
//!
//! Run this test in a fresh process with NO_COLOR=1 for monochrome coverage.
//! AGENTURM_UI_CAPTURE_DIR optionally exports the actual TestBackend cells;
//! scripts/render_rust_command_center.py renders those cells for visual review.

use super::*;
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};
use serde_json::{Value, json};

fn task(id: &str, title: &str, state: &str, project: &str, minutes: u64) -> RecordedSession {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64;
    RecordedSession {
        harness_id: "harness.codex".into(),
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
        older: Some(SessionCursor {
            harness_id: "harness.codex".into(),
            session_id: "fixture-cursor-opaque".into(),
            updated_at_unix_ns: 1,
            snapshot_id: 42.into(),
        }),
        notice: None,
        day_start_unix_ns: 1,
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
        older: Some(SessionCursor {
            harness_id: "harness.codex".into(),
            session_id: "long-catalog-cursor".into(),
            updated_at_unix_ns: 0,
            snapshot_id: 42.into(),
        }),
        notice: None,
        day_start_unix_ns: 1,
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
                        if i % 3 == 0 { "Native request" } else { "Tool" }.into(),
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
fn long_roster_window_matches_full_table_through_scroll_and_resize() {
    let mut agents = AgentList::default();
    let mut full = AgentList::default();
    let mut catalog = long_catalog(500);
    for (index, row) in catalog.sessions.iter_mut().enumerate() {
        if index % 7 == 0 {
            record_request(row, "codex_approval_request", "long-catalog-approval", true);
        } else if index % 11 == 0 {
            row.state = Some("interrupted".into());
            row.reason = Some("transport_timeout".into());
        }
    }
    agents.update(catalog.clone());
    full.update(catalog);
    let mut terminal = Terminal::new(TestBackend::new(60, 18)).unwrap();
    let mut reference = Terminal::new(TestBackend::new(60, 18)).unwrap();
    for (width, height, positions) in [
        (60, 18, [0, 1, 280, 281, 282]),
        (80, 24, [282, 283, 284, 279, 278]),
        (120, 32, [278, 279, 498, 499, 500]),
        (60, 18, [500, 499, 498, 238, 0]),
    ] {
        terminal.backend_mut().resize(width, height);
        reference.backend_mut().resize(width, height);
        for position in positions {
            for agents in [&mut agents, &mut full] {
                agents.show_more_selected = position == 500;
                agents.selection.select(Some(position.min(499)));
            }
            terminal
                .draw(|frame| draw_agents(frame, &mut agents, false, None))
                .unwrap();
            reference
                .draw(|frame| {
                    command_center::draw_full_table(frame, &mut full);
                })
                .unwrap();
            let actual = terminal.backend().buffer();
            assert_eq!(
                actual,
                reference.backend().buffer(),
                "{width}×{height} position {position}"
            );
            assert_eq!(agents.display_offset, full.display_offset);
            let focused = glyph_lines(actual)
                .into_iter()
                .find(|line| line.contains('›'))
                .unwrap();
            if let Some(row) = agents.current() {
                assert!(
                    focused.contains(row.task_title.as_deref().unwrap()),
                    "{focused}"
                );
            } else {
                assert!(focused.contains("Show more"), "{focused}");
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
    assert!(
        text.contains("primary/项目 · 1") && text.contains("other/项目 · 1"),
        "{text}"
    );
    assert!(
        text.contains("Same name") && text.contains("Errors 1"),
        "{text}"
    );

    agents.filter = Filter::Finished;
    agents.apply_filters(None);
    let text = glyph_lines(&render(&mut agents, 80, 24, false, None)).join("\n");
    assert!(
        text.contains("primary/项目 · 1") && text.contains("[Ready 1]"),
        "{text}"
    );
    assert!(
        !text.contains("Same name") && text.contains("Errors 1"),
        "{text}"
    );
    let identity = agents.current().map(session_key).unwrap();
    let mut row = agents.current().unwrap().clone();
    row.task_title = Some("修复 enriched task".into());
    agents.update(SessionCatalog {
        sessions: vec![row],
        older: None,
        notice: None,
        day_start_unix_ns: 1,
    });
    let text = glyph_lines(&render(&mut agents, 80, 24, false, None)).join("\n");
    assert_eq!(agents.current().map(session_key), Some(identity));
    assert!(
        text.contains("项目 · 1") && !text.contains("primary/项目") && !text.contains("Errors 1"),
        "{text}"
    );
    assert!(text.contains("›   修复 enriched task"), "{text}");
}

#[test]
fn evidence_projection_keeps_exact_unicode_row_focused_through_resize() {
    let mut ui = long_evidence(200);
    ui.scroll = 93;
    assert_eq!(ui.toggle_activity_prompts(), Some(true));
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
    assert_eq!(ui.toggle_activity_prompts(), Some(false));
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
            draw_agents(frame, agents, pending, message);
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

fn color(color: Color) -> Value {
    match color {
        Color::Reset => Value::Null,
        Color::Rgb(r, g, b) => json!([r, g, b]),
        Color::Indexed(index) => json!({"indexed": index}),
        other => json!(format!("{other:?}")),
    }
}

fn capture(name: &str, buffer: &Buffer) {
    let Some(directory) = std::env::var_os("AGENTURM_UI_CAPTURE_DIR") else {
        return;
    };
    let directory = std::path::Path::new(&directory);
    std::fs::create_dir_all(directory).unwrap();
    let cells = buffer
        .content()
        .iter()
        .map(|cell| {
            json!({
                "symbol": cell.symbol(),
                "fg": color(cell.fg),
                "bg": color(cell.bg),
                "bold": cell.modifier.contains(Modifier::BOLD),
                "reverse": cell.modifier.contains(Modifier::REVERSED),
                "underline": cell.modifier.contains(Modifier::UNDERLINED),
            })
        })
        .collect::<Vec<_>>();
    let profile = if colors() { "color" } else { "no-color" };
    let appearance =
        std::env::var("AGENTURM_UI_CAPTURE_THEME").unwrap_or_else(|_| "Observation".into());
    let suffix = if appearance == "Observation" {
        String::new()
    } else {
        format!("-{}", appearance.to_ascii_lowercase())
    };
    let path = directory.join(format!(
        "{name}-{}x{}-{profile}{suffix}.json",
        buffer.area.width, buffer.area.height
    ));
    std::fs::write(
        path,
        serde_json::to_vec_pretty(&json!({
            "name": name,
            "profile": profile,
            "theme": appearance,
            "width": buffer.area.width,
            "height": buffer.area.height,
            "cells": cells,
            "text": lines(buffer).join("\n"),
        }))
        .unwrap(),
    )
    .unwrap();
}

#[test]
fn command_center_pinned_frames_keep_tasks_and_controls_readable() {
    for (width, height) in [(160, 40), (120, 32), (120, 24), (80, 24), (60, 18)] {
        let mut agents = fixture();
        let identity = session_key(agents.current().unwrap());
        let buffer = render(&mut agents, width, height, false, None);
        let rendered = lines(&buffer);
        let text = rendered.join("\n");
        for expected in [
            "Views",
            "1 Agents",
            "Tasks",
            "Implement agent tool",
            "All 14",
            "Errors 1",
            "Enter inspect",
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
        assert!(!text.contains("Mira"), "delegated agents start collapsed");
        assert_eq!(
            text.contains("Selected task"),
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
                text.contains("team/agenturm"),
                "same-basename projects need distinguishing headings"
            );
            assert!(
                text.contains("lab/agenturm"),
                "same-basename projects need distinguishing headings"
            );
            assert!(
                text.contains("Prompt history"),
                "preview advertises a direct session action"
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
        capture("tasks", &buffer);
    }
}

fn record_request(owner: &mut RecordedSession, reason: &str, event: &str, seen: bool) {
    owner.pending_requests.push(RequestEntry {
        owner: WorkAnchor::from(&*owner),
        event_id: event.into(),
        revision: 0,
        timestamp: owner.updated_at_unix_ns,
        reason: reason.into(),
        seen,
        proof: RequestProof {
            snapshot_id: owner.snapshot_id,
            history_identity: None,
        },
    });
}

#[test]
fn attention_demo_rows_name_codex_approval_kiro_input_and_quiet_activity() {
    let project = "/work/agenturm-demo";
    let mut codex = task("fixture-codex-approval", "Payments", "waiting", project, 0);
    let mut kiro = task("fixture-kiro-input", "Checkout", "waiting", project, 0);
    kiro.harness_id = "harness.kiro".into();
    let quiet = task("fixture-quiet-build", "Build docs", "running", project, 8);
    record_request(&mut codex, "codex_approval_request", "codex-approval", true);
    record_request(&mut kiro, "kiro_interaction_pending", "kiro-input", false);
    let mut agents = AgentList::default();
    agents.update(SessionCatalog {
        sessions: vec![quiet, codex, kiro],
        older: None,
        notice: None,
        day_start_unix_ns: 1,
    });
    let text = lines(&render(&mut agents, 120, 32, false, None)).join("\n");
    for expected in [
        "Payments",
        "Approval",
        "Approval requested",
        "Checkout",
        "Input",
        "Input requested",
        "Build docs",
        "Working",
        "Attention 2",
    ] {
        assert!(text.contains(expected), "missing {expected}:\n{text}");
    }
    assert!(
        !text.contains("Needs you · Build docs"),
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
            navigation.contains("Views"),
            "{width}×{height}: {navigation}"
        );
        assert!(
            navigation.contains("[1 Agents]")
                && navigation.contains("2 Activity")
                && navigation.contains("3 MCP"),
            "primary navigation remains discoverable at {width}×{height}: {navigation}"
        );
        if width < 100 {
            assert!(navigation.contains(": More views"), "{navigation}");
        } else {
            assert!(navigation.contains("7 Findings"), "{navigation}");
        }
        assert!(
            !navigation.contains("╭") && !navigation.contains("╰"),
            "navigation is a single flat row, not a nested panel"
        );
        assert!(
            rendered[4].contains("Tasks"),
            "task list begins at row 5 after the one-row navigation: {width}×{height}\n{}",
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
                    notice: None,
                    day_start_unix_ns: 1,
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
            lines(&buffer).join("\n").contains("/ Cafe"),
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
            text.contains("Codex"),
            "the single provider remains discoverable"
        );
        assert!(
            text.matches("Codex").count() <= 2,
            "{width}×{height}: provider is shared context, not repeated beneath every task\n{text}"
        );
        assert!(
            text.contains("Repair prompt history"),
            "the floor keeps several tasks visible"
        );
        capture("tasks-single-provider", &buffer);
    }
}
