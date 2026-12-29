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
    // Expected state memberships are explicit: an old open request is not
    // Working; a reviewed completion is Ready but not To review; incomplete
    // request coverage cannot promote a completion to Ready. Active cases stay
    // inside the two-hour freshness window.
    let cases: &[(&str, &str, u64, &[Filter])] = &[
        ("Café compile", "running", now - 9, &[Active]),
        ("Café approval", "waiting", now - 8, &[Attention]),
        ("Café shipped", "completed", now - 7, &[Finished]),
        ("Café failure", "failed", now - 6, &[Attention, ToReview]),
        ("Café cancelled", "canceled", now - 5, &[Inactive]),
        ("Import restored", "restored", now - 4, &[Active]),
        ("Import ended", "ended", now - 3, &[ToReview]),
        ("Import waiting", "waiting", now - 2, &[]),
        ("Future stop", "interrupted", now - 1, &[Attention]),
        ("Missing time", "extension-state", 0, &[]),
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
                    let expected = |time, state, errors: bool| {
                        cases
                            .iter()
                            .filter(|(name, lifecycle, at, buckets)| {
                                (time == TimeScope::History || day.contains(at))
                                    && (state == All || buckets.contains(&state))
                                    && (!errors || matches!(*lifecycle, "failed" | "interrupted"))
                                    && (query.is_empty() || name.starts_with("Café"))
                            })
                            .map(|(name, ..)| *name)
                            .collect::<BTreeSet<_>>()
                    };
                    let rows = expected(scope, state, errors);
                    let screen = workspace_text(&mut ws, 150, 40);
                    let controls: Vec<_> = screen.lines().take(4).collect();
                    let chip = |line: &str, name: &str, count, active| {
                        let label = format!("{name} {count}");
                        assert!(line.contains(&label), "{label}: {line}");
                        assert_eq!(line.contains(&format!("[{label}]")), active, "{line}");
                    };
                    for (time, name) in [
                        (TimeScope::Today, "T Today"),
                        (TimeScope::History, "O History"),
                    ] {
                        chip(
                            controls[2],
                            name,
                            expected(time, state, errors).len(),
                            time == scope,
                        );
                    }
                    for filter in Filter::ORDER {
                        let count = expected(scope, filter, errors).len();
                        if count > 0 || filter == state {
                            chip(controls[3], filter.label(), count, filter == state);
                        } else {
                            // Empty, inactive buckets are hidden to keep the
                            // state line scannable; Tab and the palette still
                            // reach them.
                            assert!(
                                !controls[3].contains(&format!("{} {count}", filter.label())),
                                "{}: {}",
                                filter.label(),
                                controls[3]
                            );
                        }
                    }
                    let error_count = expected(scope, state, true).len();
                    if error_count > 0 || errors {
                        chip(
                            controls[3],
                            "E Failed/interrupted runs",
                            error_count,
                            errors,
                        );
                    } else {
                        assert!(!controls[3].contains("E Failed/interrupted runs"));
                    }
                    for (name, ..) in cases {
                        assert_eq!(screen.contains(name), rows.contains(name), "{screen}");
                    }
                    assert!(
                        screen.contains(&format!("{} shown", rows.len())),
                        "{screen}"
                    );
                    if let Some(selected) = ws.agents.current() {
                        let name = selected.task_title.as_deref().unwrap();
                        assert!(rows.contains(name));
                        assert_eq!(
                            screen.matches(name).count(),
                            2,
                            "roster + Selected task: {screen}"
                        );
                    } else {
                        assert!(
                            rows.is_empty() && !screen.contains("Selected task"),
                            "{screen}"
                        );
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
            "a-work-new",
            "b-work",
            "a-ready-old",
            "a-ready-new",
            "b-ready",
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
        stale,
        unknown_completed,
        idle,
        unknown_running,
        ready,
        active,
        requested,
    ]));
    assert_eq!(
        visible_ids(&agents),
        [
            "active",
            "requested",
            "ready",
            "idle",
            "unknown-running",
            "unknown-completed",
            "stale-running",
        ]
    );
}

#[test]
fn status_change_repeats_group_headings_with_section_counts() {
    let now = now_ns();
    let rows = vec![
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
    workspace.agents.update(catalog(rows));
    workspace.agents.grouping = command_center::Grouping::Project;
    workspace.agents.apply_filters(None);
    let screen = workspace_text(&mut workspace, 120, 36);
    assert!(screen.contains("alpha · 1 · Working"), "{screen}");
    assert!(screen.contains("alpha · 1 · Ready"), "{screen}");
    assert!(screen.contains("beta · 1 · Ready"), "{screen}");

    workspace.agents.grouping = command_center::Grouping::None;
    workspace.agents.apply_filters(None);
    let screen = workspace_text(&mut workspace, 120, 36);
    assert!(screen.contains("All tasks · 3"), "{screen}");
    assert!(!screen.contains("All tasks · 3 ·"), "{screen}");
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
            screen.contains("[T Today 0]")
                && screen.contains("0 shown")
                && screen.contains("No sessions updated today"),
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
            "] Older page",
            MouseEventKind::Down(MouseButton::Left)
        ));
        assert!(
            matches!(rx.try_recv(),Ok(WorkspaceRequest::Sessions(Some(cursor))) if cursor == older)
        );
    }
}

#[test]
fn counts_include_folded_matches_but_a_matching_child_of_a_filtered_parent_is_visible() {
    let mut root = session("example", "root", "running", None);
    root.task_title = Some("Build index".into());
    let mut child = session("example", "child", "completed", Some("root"));
    child.task_title = Some("Check index".into());
    let mut ws = Workspace::new();
    ws.agents.update(catalog(vec![root, child]));
    let screen = workspace_text(&mut ws, 120, 36);
    assert!(
        screen.contains("[All 2]") && screen.contains("1 shown · 1 folded"),
        "{screen}"
    );
    assert!(!screen.contains("Check index"));
    let (tx, _) = mpsc::channel();
    assert!(mouse_at(
        &mut ws,
        &tx,
        &screen,
        "Ready 1",
        MouseEventKind::Down(MouseButton::Left)
    ));
    let screen = workspace_text(&mut ws, 120, 36);
    assert!(
        screen.contains("[Ready 1]") && screen.contains("1 shown") && !screen.contains("folded"),
        "{screen}"
    );
    // A verified child label retains its parent's name as context. That does
    // not make the hidden parent a second result.
    assert_eq!(
        screen.matches("Build index › Check index").count(),
        2,
        "{screen}"
    );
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
    assert!(workspace_text(&mut ws, 60, 18).contains("Tasks · agent + subtree"));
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
