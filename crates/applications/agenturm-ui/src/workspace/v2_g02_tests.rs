//! G02 primary navigation and Inspect picker contract tests.
//!
//! These tests are black-box at the Workspace boundary so they can establish
//! the red state before the navigation implementation changes.

use super::tests::{
    catalog, mouse_at, press, prompt_page, session, session_history_page, workspace_text,
};
use super::*;
use std::collections::BTreeSet;

fn fixture_workspace() -> Workspace {
    let mut workspace = Workspace::new();
    let mut first = session("harness.codex", "v2-g02-first", "running", None);
    first.task_title = Some("Synthetic alpha task".into());
    let mut second = session("harness.pi", "v2-g02-second", "completed", None);
    second.task_title = Some("Synthetic beta task".into());
    workspace.agents.update(catalog(vec![first, second]));
    workspace
}

fn empty_page() -> HistoryPage {
    HistoryPage {
        features: Default::default(),
        history_identity: None,
        snapshot: Snapshot::default(),
        turns: Vec::new(),
        initial_pane: None,
        review_pane: None,
        operation_details: Vec::new(),
        private_telemetry_history: None,
        operation_tables: Default::default(),
        evidence_tables: Default::default(),
    }
}

fn ctrl(code: KeyCode) -> event::KeyEvent {
    event::KeyEvent::new(code, KeyModifiers::CONTROL)
}

fn click() -> event::MouseEventKind {
    event::MouseEventKind::Down(event::MouseButton::Left)
}

fn assert_three_primary(navigation: &str, context: &str) {
    for expected in ["1 Agents", "2 Work log", "Inspect"] {
        assert!(
            navigation.contains(expected),
            "{context}: missing {expected:?} in primary navigation: {navigation}"
        );
    }
    assert_eq!(
        navigation.matches("Agents").count(),
        1,
        "{context}: {navigation}"
    );
    assert_eq!(
        navigation.matches("Work log").count(),
        1,
        "{context}: {navigation}"
    );
    assert_eq!(
        navigation.matches("Inspect").count(),
        1,
        "{context}: {navigation}"
    );
    for hidden in [
        "3 MCP",
        "4 Traces",
        "5 Host",
        "6 Metrics",
        "7 Find",
        "9 Operations",
        "U Usage",
        "MCP",
        "Traces",
        "Host",
        "Metrics",
        "Findings",
    ] {
        assert!(
            !navigation.contains(hidden),
            "{context}: secondary destination {hidden:?} is still prominent: {navigation}"
        );
    }
    assert!(
        !navigation.contains('╭') && !navigation.contains('╰'),
        "{context}: primary navigation is a single flat row: {navigation}"
    );
}

#[test]
fn v2_g02_primary() {
    for (width, height) in [(120, 32), (80, 24)] {
        let mut workspace = fixture_workspace();
        let screen = workspace_text(&mut workspace, width, height);
        let navigation = screen
            .lines()
            .nth(1)
            .expect("command center navigation row");
        assert_three_primary(navigation, &format!("command center {width}×{height}"));
        let rows: Vec<_> = screen.lines().collect();
        assert!(
            rows.get(4).is_some_and(|row| row.contains("Tasks")),
            "task list begins on row 5 at {width}×{height}: {screen}"
        );

        let (sender, _requests) = mpsc::channel();
        assert!(!press(&mut workspace, &sender, KeyCode::Char('2')));
        workspace.finish(Ok(WorkspaceResponse::History(empty_page())));
        let history = workspace_text(&mut workspace, width, height);
        let navigation = history.lines().next().expect("history navigation row");
        assert_three_primary(navigation, &format!("work log {width}×{height}"));
    }
}

#[test]
fn v2_g02_numeric() {
    let (sender, requests) = mpsc::channel();
    let mut workspace = fixture_workspace();
    for (key, expected) in [
        ('2', WorkspaceView::Activity),
        ('3', WorkspaceView::Mcp),
        ('4', WorkspaceView::Traces),
        ('6', WorkspaceView::Metrics),
        ('7', WorkspaceView::Findings),
    ] {
        assert!(!press(&mut workspace, &sender, KeyCode::Char(key)));
        match requests.try_recv().expect("history request") {
            WorkspaceRequest::History {
                selection: HistorySelection::All(view),
                before: None,
                ..
            } => assert_eq!(view, expected, "numeric key {key} keeps its mapping"),
            _ => panic!("numeric key {key} did not route to {expected:?}"),
        }
        workspace.finish(Ok(WorkspaceResponse::History(empty_page())));
        assert_eq!(workspace.history.len(), 1);
    }
    assert!(!press(&mut workspace, &sender, KeyCode::Char('5')));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::Work(WorkCommand::HostHistory(None)))
    ));
    workspace.pending = None;
    assert!(!press(&mut workspace, &sender, KeyCode::Char('1')));
    assert!(workspace.history.is_empty());

    // Command palette remains intact and can still open the Inspect picker.
    let roster = workspace_text(&mut workspace, 120, 32);
    assert!(!workspace.key(&sender, ctrl(KeyCode::Char('p'))));
    assert!(workspace.palette.is_open());
    for ch in "inspect destinations".chars() {
        assert!(!press(&mut workspace, &sender, KeyCode::Char(ch)));
    }
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    assert!(!workspace.palette.is_open());
    let picker = workspace_text(&mut workspace, 120, 32);
    assert!(
        picker.contains("Inspector") || picker.contains("Operations"),
        "palette opens the Inspect picker: {picker}"
    );
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert_eq!(workspace_text(&mut workspace, 120, 32), roster);

    // Palette destination commands keep their existing mappings.
    assert!(!workspace.key(&sender, ctrl(KeyCode::Char('p'))));
    for ch in "traces".chars() {
        assert!(!press(&mut workspace, &sender, KeyCode::Char(ch)));
    }
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::History {
            selection: HistorySelection::All(WorkspaceView::Traces),
            ..
        })
    ));
}

#[test]
fn v2_g02_picker() {
    let (sender, requests) = mpsc::channel();
    let mut workspace = fixture_workspace();
    assert!(!press(&mut workspace, &sender, KeyCode::Down));
    let selected = workspace.agents.current().cloned();
    let origin = workspace_text(&mut workspace, 120, 32);

    assert!(!press(&mut workspace, &sender, KeyCode::Char('I')));
    let opened = workspace_text(&mut workspace, 120, 32);
    assert_ne!(opened, origin, "Inspect opens a picker overlay");
    for expected in [
        "Inspect",
        "Search",
        "MCP",
        "Traces",
        "Host",
        "Metrics",
        "Findings",
        "Operations",
        "Usage",
        "Back",
        "Esc back",
    ] {
        assert!(
            opened.contains(expected),
            "picker missing {expected:?}:\n{opened}"
        );
    }
    assert!(workspace.history.is_empty());
    assert!(!workspace.help.is_open());
    assert!(!workspace.palette.is_open());
    assert_ne!(workspace.focus(), keymap::Focus::CommandCenter);
    assert!(requests.try_recv().is_err());

    // Escape closes the picker and restores the exact origin.
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert_eq!(workspace_text(&mut workspace, 120, 32), origin);
    assert_eq!(workspace.agents.current().cloned(), selected);

    // Focus + Enter: Tab moves from Search to the first destination, Enter opens it.
    assert!(!press(&mut workspace, &sender, KeyCode::Char('I')));
    assert!(!press(&mut workspace, &sender, KeyCode::Tab));
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::History {
            selection: HistorySelection::All(WorkspaceView::Mcp),
            ..
        })
    ));
    workspace.finish(Ok(WorkspaceResponse::History(empty_page())));
    assert!(matches!(
        workspace.history[0].selection,
        HistorySelection::All(WorkspaceView::Mcp)
    ));

    // From a secondary destination, the primary bar stays three destinations,
    // and cancelling the picker restores the exact secondary view.
    let mcp_origin = workspace_text(&mut workspace, 80, 24);
    assert_three_primary(mcp_origin.lines().next().unwrap(), "MCP destination 80×24");
    assert!(!press(&mut workspace, &sender, KeyCode::Char('I')));
    assert_ne!(workspace_text(&mut workspace, 80, 24), mcp_origin);
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert_eq!(workspace_text(&mut workspace, 80, 24), mcp_origin);
    assert!(matches!(
        workspace.history[0].selection,
        HistorySelection::All(WorkspaceView::Mcp)
    ));

    // Traces is reachable via the same picker from the MCP view.
    assert!(!press(&mut workspace, &sender, KeyCode::Char('I')));
    assert!(!press(&mut workspace, &sender, KeyCode::Tab));
    assert!(!press(&mut workspace, &sender, KeyCode::Tab));
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::History {
            selection: HistorySelection::All(WorkspaceView::Traces),
            ..
        })
    ));
    workspace.finish(Ok(WorkspaceResponse::History(empty_page())));
    assert!(matches!(
        workspace.history[0].selection,
        HistorySelection::All(WorkspaceView::Traces)
    ));

    // Back is a visible control, reachable by Shift+Tab and Enter.
    let traces_origin = workspace_text(&mut workspace, 80, 24);
    assert!(!press(&mut workspace, &sender, KeyCode::Char('I')));
    assert!(!press(&mut workspace, &sender, KeyCode::BackTab));
    assert!(workspace_text(&mut workspace, 80, 24).contains("› Back"));
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    assert_eq!(workspace_text(&mut workspace, 80, 24), traces_origin);

    // Back to Agents; mouse clicks open the picker, move focus and activate.
    assert!(!press(&mut workspace, &sender, KeyCode::Char('1')));
    assert!(workspace.history.is_empty());
    let roster = workspace_text(&mut workspace, 80, 24);
    assert!(mouse_at(
        &mut workspace,
        &sender,
        &roster,
        "Inspect",
        click()
    ));
    let picker = workspace_text(&mut workspace, 80, 24);
    assert!(picker.contains("› Search"));
    assert!(requests.try_recv().is_err());
    assert!(!press(&mut workspace, &sender, KeyCode::Tab));
    assert!(workspace_text(&mut workspace, 80, 24).contains("› MCP"));
    let picker = workspace_text(&mut workspace, 80, 24);
    assert!(mouse_at(
        &mut workspace,
        &sender,
        &picker,
        "Search",
        click()
    ));
    let picker = workspace_text(&mut workspace, 80, 24);
    assert!(
        picker.contains("› Search"),
        "mouse focuses search: {picker}"
    );
    assert!(!picker.contains("› MCP"));
    assert!(mouse_at(
        &mut workspace,
        &sender,
        &picker,
        "Metrics",
        click()
    ));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::History {
            selection: HistorySelection::All(WorkspaceView::Metrics),
            ..
        })
    ));
    workspace.finish(Ok(WorkspaceResponse::History(empty_page())));
    let metrics_origin = workspace_text(&mut workspace, 80, 24);
    assert!(mouse_at(
        &mut workspace,
        &sender,
        &metrics_origin,
        "Inspect",
        click()
    ));
    let picker = workspace_text(&mut workspace, 80, 24);
    assert!(mouse_at(&mut workspace, &sender, &picker, "Back", click()));
    assert_eq!(workspace_text(&mut workspace, 80, 24), metrics_origin);
    assert!(matches!(
        workspace.history[0].selection,
        HistorySelection::All(WorkspaceView::Metrics)
    ));

    // Host is explicitly reachable through the same picker focus order.
    assert!(!press(&mut workspace, &sender, KeyCode::Char('I')));
    for _ in 0..3 {
        assert!(!press(&mut workspace, &sender, KeyCode::Tab));
    }
    assert!(
        workspace_text(&mut workspace, 80, 24).contains("› Host"),
        "Host is reachable through the Inspect picker"
    );
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::Work(WorkCommand::HostHistory(None)))
    ));
    workspace.pending = None;
}

#[test]
fn v2_g02_typing() {
    let (sender, requests) = mpsc::channel();
    let mut workspace = fixture_workspace();
    let selected = workspace.agents.current().cloned();
    let origin = workspace_text(&mut workspace, 120, 32);
    assert!(!press(&mut workspace, &sender, KeyCode::Char('I')));
    assert!(!press(&mut workspace, &sender, KeyCode::Tab));

    let typed = "q?4d1:p6";
    for ch in typed.chars() {
        assert!(
            !press(&mut workspace, &sender, KeyCode::Char(ch)),
            "{ch:?} must be search text"
        );
    }
    assert!(
        requests.try_recv().is_err(),
        "typing never triggers actions"
    );
    assert!(!workspace.help.is_open());
    assert!(!workspace.palette.is_open());
    assert!(workspace.history.is_empty());
    assert!(!workspace.agents.paused);
    assert_eq!(workspace.agents.current().cloned(), selected);
    assert_eq!(workspace.agents.filter, Filter::All);
    assert_eq!(workspace.agents.time_scope, TimeScope::History);
    let screen = workspace_text(&mut workspace, 120, 32);
    assert!(
        screen.contains(typed),
        "typed query stays visible: {screen}"
    );
    assert!(
        screen.contains("› Search"),
        "typing returns focus to Search: {screen}"
    );
    assert!(!screen.contains("› MCP"));
    assert_ne!(screen, origin);

    for _ in 0..typed.chars().count() {
        assert!(!press(&mut workspace, &sender, KeyCode::Backspace));
    }
    for ch in "metrics".chars() {
        assert!(!press(&mut workspace, &sender, KeyCode::Char(ch)));
    }
    let filtered = workspace_text(&mut workspace, 120, 32);
    assert!(filtered.contains("1 match"), "{filtered}");
    assert!(filtered.contains("Metrics"), "{filtered}");
    for hidden in ["MCP", "Traces", "Host", "Findings", "Operations", "Usage"] {
        assert!(
            !filtered.contains(hidden),
            "{hidden:?} should be filtered out:\n{filtered}"
        );
    }
    assert!(requests.try_recv().is_err());
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::History {
            selection: HistorySelection::All(WorkspaceView::Metrics),
            ..
        })
    ));
    workspace.finish(Ok(WorkspaceResponse::History(empty_page())));

    // Negative control: after the picker closes, occupied keys work normally.
    assert!(!press(&mut workspace, &sender, KeyCode::Char('2')));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::History {
            selection: HistorySelection::All(WorkspaceView::Activity),
            ..
        })
    ));
    workspace.finish(Ok(WorkspaceResponse::History(empty_page())));
    assert!(!press(&mut workspace, &sender, KeyCode::Char('4')));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::History {
            selection: HistorySelection::All(WorkspaceView::Traces),
            ..
        })
    ));
    workspace.finish(Ok(WorkspaceResponse::History(empty_page())));
    let mut root = fixture_workspace();
    assert!(
        press(&mut root, &sender, KeyCode::Char('q')),
        "q still quits outside the picker"
    );
}

#[test]
fn v2_g02_focus() {
    let (sender, requests) = mpsc::channel();
    let mut workspace = fixture_workspace();
    let origin = workspace_text(&mut workspace, 120, 32);
    assert!(!press(&mut workspace, &sender, KeyCode::Char('I')));
    assert!(matches!(workspace.focus(), keymap::Focus::InspectPicker));
    assert_eq!(format!("{:?}", workspace.focus()), "InspectPicker");
    assert!(workspace.focus().text_entry());
    assert!(workspace.focus().chooser());

    let initial = workspace_text(&mut workspace, 120, 32);
    assert!(initial.contains("› Search"), "{initial}");
    assert!(
        initial.contains('▏'),
        "focused search shows a caret: {initial}"
    );
    let mut screens = BTreeSet::new();
    screens.insert(initial.clone());
    let mut focused_count = 0usize;
    let mut previous = initial.clone();
    for (token, label) in [
        ("› MCP", "MCP"),
        ("› Traces", "Traces"),
        ("› Host", "Host"),
        ("› Metrics", "Metrics"),
        ("› Findings", "Findings"),
        ("› Operations", "Operations"),
        ("› Usage", "Usage"),
        ("› Back", "Back"),
    ] {
        assert!(!press(&mut workspace, &sender, KeyCode::Tab));
        let screen = workspace_text(&mut workspace, 120, 32);
        assert!(
            screen.contains(token),
            "expected focus on {label}:\n{screen}"
        );
        if screen != previous {
            focused_count += 1;
        }
        screens.insert(screen.clone());
        previous = screen;
    }
    assert!(!press(&mut workspace, &sender, KeyCode::Tab));
    assert_eq!(
        workspace_text(&mut workspace, 120, 32),
        initial,
        "Tab cycles all visible controls back to Search"
    );
    assert!(
        focused_count > 0,
        "focus must move through rendered controls"
    );
    assert!(
        screens.len() >= 7,
        "focus count must cover all seven visible controls, got {}",
        screens.len()
    );

    // Shift+Tab reverses from Search to Back; Enter activates Back.
    assert!(!press(&mut workspace, &sender, KeyCode::BackTab));
    assert!(workspace_text(&mut workspace, 120, 32).contains("› Back"));
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    assert_eq!(workspace_text(&mut workspace, 120, 32), origin);
    assert!(workspace.history.is_empty());

    // Arrow keys walk visible destinations; Enter opens the focused control.
    assert!(!press(&mut workspace, &sender, KeyCode::Char('I')));
    assert!(!press(&mut workspace, &sender, KeyCode::Down));
    assert!(workspace_text(&mut workspace, 120, 32).contains("› MCP"));
    for _ in 0..4 {
        assert!(!press(&mut workspace, &sender, KeyCode::Down));
    }
    assert!(workspace_text(&mut workspace, 120, 32).contains("› Findings"));
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::History {
            selection: HistorySelection::All(WorkspaceView::Findings),
            ..
        })
    ));
    workspace.finish(Ok(WorkspaceResponse::History(empty_page())));
    let findings_origin = workspace_text(&mut workspace, 120, 32);

    // Filtering reduces the visible controls tab cycles through.
    assert!(!press(&mut workspace, &sender, KeyCode::Char('I')));
    for ch in "host".chars() {
        assert!(!press(&mut workspace, &sender, KeyCode::Char(ch)));
    }
    assert!(!press(&mut workspace, &sender, KeyCode::Tab));
    assert!(workspace_text(&mut workspace, 120, 32).contains("› Host"));
    assert!(!press(&mut workspace, &sender, KeyCode::Tab));
    assert!(workspace_text(&mut workspace, 120, 32).contains("› Back"));
    assert!(!press(&mut workspace, &sender, KeyCode::Tab));
    assert!(workspace_text(&mut workspace, 120, 32).contains("› Search"));
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert_eq!(workspace_text(&mut workspace, 120, 32), findings_origin);
}

#[test]
fn v2_g02_search_focus() {
    let (sender, requests) = mpsc::channel();
    let mut workspace = fixture_workspace();
    assert!(!press(&mut workspace, &sender, KeyCode::Char('I')));
    for _ in 0..5 {
        assert!(!press(&mut workspace, &sender, KeyCode::Down));
    }
    let screen = workspace_text(&mut workspace, 80, 24);
    assert!(screen.contains("› Findings"), "{screen}");
    assert!(mouse_at(
        &mut workspace,
        &sender,
        &screen,
        "Search",
        click()
    ));
    let search = workspace_text(&mut workspace, 80, 24);
    assert!(search.contains("› Search"), "{search}");
    assert!(!search.contains("› Findings"));
    assert!(requests.try_recv().is_err());
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::History {
            selection: HistorySelection::All(WorkspaceView::Mcp),
            ..
        })
    ));
}

#[test]
fn v2_g02_prompts_isolation() {
    let (sender, requests) = mpsc::channel();
    let mut workspace = fixture_workspace();
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::History {
            selection: HistorySelection::Session(_, SessionView::Overview),
            ..
        })
    ));
    workspace.finish(Ok(WorkspaceResponse::History(session_history_page(&[
        "Session overview",
        "Session details",
    ]))));
    assert!(!press(&mut workspace, &sender, KeyCode::Right));
    assert_eq!(workspace.inspector_tab(), inspector::Tab::Prompts);
    let anchor = match requests.try_recv().expect("prompts request") {
        WorkspaceRequest::Work(WorkCommand::Prompts(anchor)) => anchor,
        _ => panic!("expected the Prompts navigator request"),
    };
    workspace.finish(Ok(WorkspaceResponse::Work(WorkResult::PromptHistory(
        prompt_page(anchor),
    ))));
    assert_eq!(workspace.focus(), keymap::Focus::PromptNavigator);
    assert!(workspace.prompt_nav.is_some());
    assert!(requests.try_recv().is_err());

    let origin = workspace_text(&mut workspace, 120, 32);
    assert!(
        origin.lines().next().unwrap().contains("I Inspect"),
        "Prompts inspector keeps the primary bar: {origin}"
    );

    // Open from Prompts via the action key. Picker keys win over inline
    // prompt navigation and reader interception.
    assert!(!press(&mut workspace, &sender, KeyCode::Char('I')));
    let picker = workspace_text(&mut workspace, 120, 32);
    assert!(picker.contains("Operations") && picker.contains("Usage"), "{picker}");
    assert!(!press(&mut workspace, &sender, KeyCode::Tab));
    let tabbed = workspace_text(&mut workspace, 120, 32);
    assert!(tabbed.contains("› Details"), "{tabbed}");
    assert_eq!(workspace.inspector_tab(), inspector::Tab::Prompts);
    assert_eq!(workspace.focus(), keymap::Focus::InspectPicker);
    assert!(
        requests.try_recv().is_err(),
        "Tab must not move inspector sections"
    );

    for ch in "23?:q[5]".chars() {
        assert!(
            !press(&mut workspace, &sender, KeyCode::Char(ch)),
            "{ch:?} must be picker search text"
        );
    }
    assert!(
        requests.try_recv().is_err(),
        "typing digits and punctuation in the picker must not request a view or move prompts"
    );
    assert_eq!(workspace.inspector_tab(), inspector::Tab::Prompts);
    assert_eq!(workspace.focus(), keymap::Focus::InspectPicker);
    assert!(workspace.prompt_nav.is_some());
    assert!(!workspace.help.is_open());
    assert!(!workspace.palette.is_open());
    let typed = workspace_text(&mut workspace, 120, 32);
    assert!(typed.contains("23?:q[5]"), "{typed}");
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert_eq!(workspace_text(&mut workspace, 120, 32), origin);
    assert_eq!(workspace.focus(), keymap::Focus::PromptNavigator);
    assert_eq!(workspace.inspector_tab(), inspector::Tab::Prompts);
    assert!(workspace.prompt_nav.is_some());
    assert!(requests.try_recv().is_err());

    // Palette path run_action(GO_INSPECT) uses the same safe gate and isolation.
    assert!(!workspace.key(&sender, ctrl(KeyCode::Char('p'))));
    assert!(workspace.palette.is_open());
    for ch in "inspect destinations".chars() {
        assert!(!press(&mut workspace, &sender, KeyCode::Char(ch)));
    }
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    assert!(!workspace.palette.is_open());
    let picker = workspace_text(&mut workspace, 120, 32);
    assert!(picker.contains("Operations") && picker.contains("Usage"), "{picker}");
    assert!(!press(&mut workspace, &sender, KeyCode::Char('4')));
    assert!(!press(&mut workspace, &sender, KeyCode::Char('?')));
    assert!(requests.try_recv().is_err());
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert_eq!(workspace_text(&mut workspace, 120, 32), origin);
    assert_eq!(workspace.focus(), keymap::Focus::PromptNavigator);

    // Mouse activation of the primary Inspect control has the same isolation.
    assert!(mouse_at(
        &mut workspace,
        &sender,
        &origin,
        "Inspect",
        click()
    ));
    let picker = workspace_text(&mut workspace, 120, 32);
    assert!(picker.contains("Operations") && picker.contains("Usage"), "{picker}");
    assert!(!press(&mut workspace, &sender, KeyCode::Char('2')));
    assert!(requests.try_recv().is_err());
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert_eq!(workspace_text(&mut workspace, 120, 32), origin);
    assert_eq!(workspace.focus(), keymap::Focus::PromptNavigator);
}

#[test]
fn v2_g02_help() {
    let (sender, requests) = mpsc::channel();
    let mut workspace = fixture_workspace();
    assert!(!press(&mut workspace, &sender, KeyCode::F(1)));
    assert!(workspace.help.is_open());
    let inventory = workspace
        .help
        .lines()
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    for expected in [
        "Inspect destinations",
        "MCP",
        "Traces",
        "Host",
        "Metrics",
        "Findings",
    ] {
        assert!(
            inventory.contains(expected),
            "help inventory missing {expected}: {inventory}"
        );
    }
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));

    let origin = workspace_text(&mut workspace, 120, 32);
    assert!(!press(&mut workspace, &sender, KeyCode::Char('I')));
    let picker = workspace_text(&mut workspace, 120, 32);
    assert!(!press(&mut workspace, &sender, KeyCode::F(1)));
    assert!(workspace.help.is_open());
    let help = workspace_text(&mut workspace, 120, 32);
    assert!(help.contains("Help · Inspect destinations"), "{help}");
    assert!(help.contains("Inspect picker"), "{help}");
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert!(!workspace.help.is_open());
    assert_eq!(
        workspace_text(&mut workspace, 120, 32),
        picker,
        "closing help returns to the open picker"
    );
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert_eq!(workspace_text(&mut workspace, 120, 32), origin);
    assert!(requests.try_recv().is_err());
}

#[test]
fn v2_g02_audit() {
    let inspect_actions: Vec<_> = keymap::ACTIONS
        .iter()
        .filter(|action| {
            action
                .keys
                .split(|character: char| !character.is_ascii_alphanumeric())
                .any(|token| token == "I")
        })
        .collect();
    assert_eq!(
        inspect_actions.len(),
        1,
        "Inspect uses one unoccupied action key"
    );
    assert_eq!(inspect_actions[0].id, keymap::id::GO_INSPECT);
    assert!(
        inspect_actions[0].label.to_lowercase().contains("inspect"),
        "unexpected action for I: {}",
        inspect_actions[0].label
    );
    assert_eq!(inspect_actions[0].keys, "I");
    assert!(
        !keymap::ACTIONS
            .iter()
            .any(|action| action.keys == "i" || action.keys.starts_with("i ")),
        "lowercase i stays unused in the shared inventory"
    );
    for (key, destination) in [
        ('1', Destination::Agents),
        ('2', Destination::Activity),
        ('3', Destination::Mcp),
        ('4', Destination::Traces),
        ('5', Destination::Host),
        ('6', Destination::Metrics),
        ('7', Destination::Findings),
    ] {
        assert_eq!(keymap::destination(KeyCode::Char(key)), Some(destination));
    }
    assert_eq!(keymap::destination(KeyCode::Char('I')), None);
}
