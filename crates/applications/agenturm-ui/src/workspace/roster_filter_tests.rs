//! Count, row and selection oracles over synthetic owners, not screenshots of user history.
use super::tests::{catalog, mouse_at, pending_request, press, session, workspace_text};
use super::*;
use crossterm::event::{MouseButton, MouseEventKind};

#[test]
fn rendered_facets_predict_membership_with_other_filters_in_force() {
    use Filter::*;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64;
    // Explicit lifecycle membership for the target filters. Incomplete
    // request coverage keeps a completion out of Completed; recorded waiting
    // is an attention wait under the shared lifecycle contract.
    let cases: &[(&str, &str, u64, &[Filter])] = &[
        ("Café compile", "running", now - 9, &[Active]),
        ("Café approval", "waiting", now - 8, &[Attention]),
        ("Café shipped", "completed", now - 7, &[Finished]),
        ("Café failure", "failed", now - 6, &[Attention, ToReview]),
        ("Café cancelled", "canceled", now - 5, &[Finished, Inactive]),
        ("Import restored", "restored", now - 4, &[Active]),
        ("Import ended", "ended", now - 3, &[ToReview]),
        ("Import waiting", "waiting", now - 2, &[Attention]),
        ("Future stop", "interrupted", now - 1, &[Attention]),
        ("Missing time", "extension-state", 0, &[Finished]),
    ];
    let rows = cases
        .iter()
        .enumerate()
        .map(|(i, &(title, state, at, _))| {
            let mut row = session("fixture.extension", &format!("owner-{i}"), state, None);
            row.task_title = Some(title.into());
            row.updated_at_unix_ns = at;
            if i == 1 {
                row.pending_requests.push(pending_request(&row));
            }
            row.reviewed = i == 2;
            row.pending_status_known = i != 6;
            row.review_status_known = i != 8;
            row
        })
        .collect();
    let mut page = catalog(rows);
    let day = (now - 60)..(now + 60);
    page.local_day = day.clone();
    let mut ws = Workspace::new();
    ws.agents.update(page);
    for scope in [TimeScope::Today, TimeScope::History] {
        for errors in [false, true] {
            for query in ["", "CAFÉ"] {
                for state in Filter::ORDER {
                    ws.agents.time_scope = scope;
                    ws.agents.filter = state;
                    ws.agents.failed_runs_only = errors;
                    ws.agents.search = query.into();
                    ws.agents.apply_filters(None);
                    let base_ok = |case: &&(&str, &str, u64, &[Filter])| {
                        let (name, lifecycle, at, _) = **case;
                        (scope == TimeScope::History || day.contains(&at))
                            && (!errors || matches!(lifecycle, "failed" | "interrupted"))
                            && (query.is_empty() || name.starts_with("Café"))
                    };
                    let expected = cases
                        .iter()
                        .filter(|case| base_ok(case) && (state == All || case.3.contains(&state)))
                        .map(|(name, ..)| (*name).to_owned())
                        .collect::<BTreeSet<_>>();
                    let actual = ws
                        .agents
                        .visible
                        .iter()
                        .map(|item| {
                            ws.agents.catalog.as_ref().unwrap().sessions[item.index]
                                .task_title
                                .as_deref()
                                .unwrap()
                                .to_owned()
                        })
                        .collect::<BTreeSet<_>>();
                    assert_eq!(actual, expected, "{scope:?} {errors} {query:?} {state:?}");
                    let screen = workspace_text(&mut ws, 150, 40);
                    let lines: Vec<_> = screen.lines().collect();
                    assert!(lines[2].contains("All"), "{screen}");
                    assert!(
                        lines[3].contains(&format!("{} shown", expected.len())),
                        "{scope:?} {errors} {query:?} {state:?}: {screen}"
                    );
                    if Filter::PRIMARY.contains(&state) {
                        let base_count = cases.iter().filter(base_ok).count();
                        let attention = cases
                            .iter()
                            .filter(|case| base_ok(case) && case.3.contains(&Attention))
                            .count();
                        let working = cases
                            .iter()
                            .filter(|case| base_ok(case) && case.3.contains(&Active))
                            .count();
                        let completed = base_count.saturating_sub(attention + working);
                        let count = match state {
                            All => base_count,
                            Attention => attention,
                            Active => working,
                            Finished => completed,
                            _ => 0,
                        };
                        let label = format!("{} {count}", state.label());
                        let expected_chip = if ws.agents.filter == state {
                            format!("[{label}]")
                        } else {
                            label
                        };
                        assert!(
                            lines[2].contains(&expected_chip),
                            "{}: missing {expected_chip:?}:\n{screen}",
                            state.label()
                        );
                    } else if state == Inactive || state == ToReview {
                        assert!(!lines[2].contains(&format!("[{}", state.label())));
                    }
                    for (name, ..) in cases {
                        if expected.contains(*name) {
                            assert!(screen.contains(name), "{name}: {screen}");
                        }
                    }
                    if errors && query.is_empty() {
                        assert!(lines[3].contains("Failed/interrupted runs"), "{screen}");
                    }
                }
            }
        }
    }
}

fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64
}

fn projected(mut row: RecordedSession, project: &str, at: u64) -> RecordedSession {
    row.project_path = Some(project.into());
    row.project_origin = Some(ProjectOrigin::NativeRecordedWorkspace);
    row.updated_at_unix_ns = at;
    row
}

fn visible_ids(agents: &AgentList) -> Vec<String> {
    agents
        .visible
        .iter()
        .map(|item| {
            agents.catalog.as_ref().unwrap().sessions[item.index]
                .session_id
                .clone()
        })
        .collect()
}

#[test]
fn status_bands_precede_group_recency_in_every_grouping() {
    let now = now_ns();
    let rows = vec![
        projected(
            session("harness.alpha", "a-working", "running", None),
            "/work/alpha",
            now - 5_000_000_000,
        ),
        projected(
            session("harness.alpha", "a-idle", "idle", None),
            "/work/alpha",
            now - 1_000_000_000,
        ),
        projected(
            session("harness.alpha", "a-ready", "completed", None),
            "/work/alpha",
            now - 3_000_000_000,
        ),
        projected(
            session("harness.beta", "b-working", "running", None),
            "/work/beta",
            now - 6_000_000_000,
        ),
        projected(
            session("harness.beta", "b-ready", "completed", None),
            "/work/beta",
            now - 4_000_000_000,
        ),
    ];
    let expected = ["a-working", "b-working", "a-ready", "b-ready", "a-idle"];
    for grouping in [
        command_center::Grouping::Project,
        command_center::Grouping::Source,
        command_center::Grouping::None,
    ] {
        let mut agents = AgentList {
            grouping,
            ..AgentList::default()
        };
        agents.update(catalog(rows.clone()));
        assert_eq!(visible_ids(&agents), expected, "{grouping:?}");
    }
}

#[test]
fn status_sections_order_their_own_rows_newest_first() {
    let now = now_ns();
    let rows = vec![
        projected(
            session("harness.alpha", "a-work-old", "running", None),
            "/work/alpha",
            now - 1_000_000_000,
        ),
        projected(
            session("harness.alpha", "a-work-new", "running", None),
            "/work/alpha",
            now - 5_000_000_000,
        ),
        projected(
            session("harness.beta", "b-work", "running", None),
            "/work/beta",
            now - 3_000_000_000,
        ),
        projected(
            session("harness.alpha", "a-ready-old", "completed", None),
            "/work/alpha",
            now - 2_000_000_000,
        ),
        projected(
            session("harness.alpha", "a-ready-new", "completed", None),
            "/work/alpha",
            now - 6_000_000_000,
        ),
        projected(
            session("harness.beta", "b-ready", "completed", None),
            "/work/beta",
            now - 4_000_000_000,
        ),
        projected(
            session("harness.charlie", "c-idle", "idle", None),
            "/work/charlie",
            now - 500_000_000,
        ),
    ];
    let mut agents = AgentList::default();
    agents.update(catalog(rows));
    assert_eq!(
        visible_ids(&agents),
        [
            "a-work-old",
            "b-work",
            "a-work-new",
            "a-ready-old",
            "b-ready",
            "a-ready-new",
            "c-idle",
        ]
    );
}

#[test]
fn status_rank_uses_filter_coverage_and_current_freshness() {
    let now = now_ns();
    let mut requested = session("harness.fixture", "requested", "completed", None);
    requested.updated_at_unix_ns = now - 7_000_000_000;
    requested.pending_requests.push(pending_request(&requested));
    let mut active = session("harness.fixture", "active", "running", None);
    active.updated_at_unix_ns = now - 1_000_000_000;
    let mut ready = session("harness.fixture", "ready", "completed", None);
    ready.updated_at_unix_ns = now - 2_000_000_000;
    let mut unknown_running = session("harness.fixture", "unknown-running", "running", None);
    unknown_running.updated_at_unix_ns = now - 5_000_000_000;
    unknown_running.pending_status_known = false;
    let mut idle = session("harness.fixture", "idle", "idle", None);
    idle.updated_at_unix_ns = now - 4_000_000_000;
    let mut unknown_completed = session("harness.fixture", "unknown-completed", "completed", None);
    unknown_completed.updated_at_unix_ns = now - 6_000_000_000;
    unknown_completed.pending_status_known = false;
    let mut stale = session("harness.fixture", "stale-running", "running", None);
    stale.updated_at_unix_ns = now - 3 * 60 * 60 * 1_000_000_000;
    let mut agents = AgentList {
        grouping: command_center::Grouping::None,
        ..AgentList::default()
    };
    agents.update(catalog(vec![
        stale.clone(),
        unknown_completed.clone(),
        idle,
        unknown_running.clone(),
        ready.clone(),
        active.clone(),
        requested,
    ]));
    assert_eq!(
        visible_ids(&agents),
        [
            "active",
            "unknown-running",
            "stale-running",
            "ready",
            "unknown-completed",
            "requested",
            "idle",
        ]
    );
    assert!(Filter::Active.accepts(&active));
    assert!(!Filter::Active.accepts(&unknown_running));
    assert!(!Filter::Active.accepts(&stale));
    assert!(Filter::Finished.accepts(&ready));
    assert!(!Filter::Finished.accepts(&unknown_completed));
}

#[test]
fn status_change_repeats_section_headings_with_counts() {
    let now = now_ns();
    let mut rows = vec![
        projected(
            session("harness.alpha", "alpha-working", "running", None),
            "/work/alpha",
            now - 1_000_000_000,
        ),
        projected(
            session("harness.alpha", "alpha-ready", "completed", None),
            "/work/alpha",
            now - 2_000_000_000,
        ),
        projected(
            session("harness.beta", "beta-ready", "completed", None),
            "/work/beta",
            now - 3_000_000_000,
        ),
    ];
    let mut workspace = Workspace::new();
    workspace.agents.update(catalog(rows.clone()));
    let screen = workspace_text(&mut workspace, 120, 36);
    for expected in [
        "AGENTURM",
        "0 need attention · 1 working · 2 completed",
        "WORKING",
        "COMPLETED",
    ] {
        assert!(screen.contains(expected), "missing {expected}:\n{screen}");
    }
    assert!(!screen.contains("NEEDS ATTENTION"), "{screen}");
    assert!(!screen.contains("alpha · 1 ·"), "{screen}");

    workspace.agents.grouping = command_center::Grouping::Project;
    workspace.agents.apply_filters(None);
    let grouped = workspace_text(&mut workspace, 120, 36);
    assert!(
        grouped.contains("WORKING") && grouped.contains("COMPLETED"),
        "{grouped}"
    );
    assert!(!grouped.contains("alpha · 1 ·"), "{grouped}");

    rows[0].state = Some("completed".into());
    workspace.agents.update(catalog(rows));
    let screen = workspace_text(&mut workspace, 120, 36);
    assert!(
        screen.contains("0 need attention · 0 working · 3 completed"),
        "{screen}"
    );
    assert!(screen.contains("COMPLETED"), "{screen}");
    assert!(!screen.contains("WORKING"), "{screen}");
}

#[test]
fn equal_status_sections_and_rows_have_deterministic_ties() {
    let now = now_ns();
    let rows = vec![
        projected(
            session("harness.fixture", "z", "idle", None),
            "/work/alpha",
            now,
        ),
        projected(
            session("harness.fixture", "a", "idle", None),
            "/work/alpha",
            now,
        ),
        projected(
            session("harness.other", "a", "idle", None),
            "/work/alpha",
            now,
        ),
    ];
    let mut agents = AgentList::default();
    agents.update(catalog(rows));
    let owners = agents
        .visible
        .iter()
        .map(|item| {
            let row = &agents.catalog.as_ref().unwrap().sessions[item.index];
            (row.harness_id.as_str(), row.session_id.as_str())
        })
        .collect::<Vec<_>>();
    assert_eq!(
        owners,
        [
            ("harness.fixture", "a"),
            ("harness.fixture", "z"),
            ("harness.other", "a"),
        ]
    );
}

#[test]
fn empty_page_keeps_paging_and_no_hidden_selected_task() {
    let old = session("fixture", "old", "running", None);
    let mut page = catalog(vec![old]);
    page.local_day = 100..200;
    let older = SessionCursor {
        harness_id: "fixture".into(),
        session_id: "old".into(),
        updated_at_unix_ns: 1,
        snapshot_id: 9.into(),
    };
    page.older = Some(older.clone());
    for (width, height) in [(60, 18), (80, 24), (120, 36)] {
        let (tx, rx) = mpsc::channel();
        let mut ws = Workspace::new();
        ws.agents.update(page.clone());
        press(&mut ws, &tx, KeyCode::Down);
        assert!(ws.agents.show_more_selected);
        press(&mut ws, &tx, KeyCode::Char('T'));
        let screen = workspace_text(&mut ws, width, height);
        assert!(
            screen.contains("0 shown")
                && screen.contains("No sessions updated today")
                && screen.contains("Today"),
            "{screen}"
        );
        assert!(ws.agents.current().is_none() && !screen.contains("Selected task"));
        press(&mut ws, &tx, KeyCode::Enter);
        assert!(
            rx.try_recv().is_err(),
            "no invisible session or Show more row"
        );
        assert!(mouse_at(
            &mut ws,
            &tx,
            &screen,
            "Show more",
            MouseEventKind::Down(MouseButton::Left)
        ));
        assert!(
            matches!(rx.try_recv(),Ok(WorkspaceRequest::Sessions(Some(cursor))) if cursor == older)
        );
    }
}

#[test]
fn counts_follow_target_sections_and_filtered_child_selection() {
    let mut root = session("example", "root", "running", None);
    root.task_title = Some("Build index".into());
    let mut child = session("example", "child", "completed", Some("root"));
    child.task_title = Some("Check index".into());
    let mut ws = Workspace::new();
    ws.agents.update(catalog(vec![root, child]));
    let screen = workspace_text(&mut ws, 120, 36);
    assert!(
        screen.contains("[All 2]")
            && screen.contains("1 working")
            && screen.contains("1 completed")
            && screen.contains("2 shown"),
        "{screen}"
    );
    assert!(screen.contains("Build index") && screen.contains("Check index"));
    let (tx, _) = mpsc::channel();
    assert!(mouse_at(
        &mut ws,
        &tx,
        &screen,
        "Completed 1",
        MouseEventKind::Down(MouseButton::Left)
    ));
    let screen = workspace_text(&mut ws, 120, 36);
    assert!(
        screen.contains("[Completed 1]") && screen.contains("1 shown"),
        "{screen}"
    );
    assert!(screen.contains("Build index › Check index"), "{screen}");
    assert!(!screen.contains("› Build index   "), "{screen}");
    assert_eq!(ws.agents.current().unwrap().session_id, "child");
}

#[test]
fn refreshed_day_refilters_unchanged_sessions_without_a_state_transition() {
    let mut old = session("example", "day-one", "running", None);
    old.updated_at_unix_ns = 112;
    let mut new = session("example", "day-two", "completed", None);
    new.updated_at_unix_ns = 200;
    let mut page = catalog(vec![old, new]);
    page.local_day = 100..200;
    let mut agents = AgentList {
        time_scope: TimeScope::Today,
        ..AgentList::default()
    };
    agents.update(page.clone());
    assert_eq!(agents.current().unwrap().session_id, "day-one");
    page.local_day = 200..300;
    agents.update(page);
    assert_eq!(agents.current().unwrap().session_id, "day-two");
    assert_eq!(agents.visible.len(), 1);
}

#[test]
fn subtree_does_not_borrow_an_absent_or_ambiguous_discovery_parent() {
    let left = "harness.fixture.11111111111111111111111111111111";
    let right = "harness.fixture.22222222222222222222222222222222";
    let root = session(left, "shared", "running", None);
    let other = session(right, "shared", "running", None);
    let child = session(right, "worker", "completed", Some("shared"));
    let key = session_key(&root);
    for page in [
        vec![root.clone(), other.clone(), child.clone()],
        vec![other, child.clone()],
        vec![child.clone()],
    ] {
        assert_eq!(
            scope_members(&page, &key, true).0,
            BTreeSet::from([key.clone()])
        );
    }
    assert_eq!(
        scope_members(&[root, child.clone()], &key, true).0,
        BTreeSet::from([key, session_key(&child)])
    );
}

#[test]
fn chooser_cancel_preserves_home_and_reset_clears_combined_filters() {
    let mut ws = Workspace::new();
    let row = session("fixture", "one", "failed", None);
    let choice = session_choice_key(&row);
    ws.agents.update(catalog(vec![row]));
    let (tx, _) = mpsc::channel();
    ws.run_action(&tx, keymap::id::GO_HOME);
    ws.run_action(&tx, keymap::id::SESSION_CHOOSER);
    press(&mut ws, &tx, KeyCode::Esc);
    assert!(ws.home.active);
    ws.run_action(&tx, keymap::id::SCOPE_TODAY);
    assert!(!ws.home.active);
    ws.run_action(&tx, &choice);
    ws.run_action(&tx, keymap::id::SESSION_SUBTREE);
    ws.run_action(&tx, keymap::id::FAILED_RUNS);
    let screen = workspace_text(&mut ws, 120, 36);
    assert!(screen.contains("agent + subtree"), "{screen}");
    assert!(screen.contains("Failed/interrupted runs"), "{screen}");
    press(&mut ws, &tx, KeyCode::Char('/'));
    for ch in "other".chars() {
        press(&mut ws, &tx, KeyCode::Char(ch));
    }
    press(&mut ws, &tx, KeyCode::Enter);
    press(&mut ws, &tx, KeyCode::Char('!'));
    assert_eq!(ws.agents.search, "other");
    press(&mut ws, &tx, KeyCode::Char('G'));
    let grouping = ws.agents.grouping;
    ws.run_action(&tx, keymap::id::RESET);
    assert_eq!(ws.agents.current().unwrap().session_id, "one");
    assert_eq!(ws.agents.grouping, grouping);
    assert_eq!(ws.agents.time_scope, TimeScope::History);
    assert_eq!(ws.agents.filter, Filter::All);
    assert!(
        ws.agents.search.is_empty()
            && ws.agents.session_scope.is_none()
            && !ws.agents.subtree_scope
            && !ws.agents.failed_runs_only
    );
}
