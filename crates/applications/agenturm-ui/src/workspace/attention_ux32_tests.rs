//! UX32-08 attention versus historical failures review tests.
//!
//! Synthetic, fixed-clock reproduction of the shared `build_classic` fixture
//! metadata: 22 historical failed/interrupted runs (16 failed + 6 interrupted)
//! plus one separate live pending approval request. These are tests and
//! recorded expectations only; they intentionally freeze Classic behavior and
//! never change product behavior.
//!
//! Classification table for the fixed fixture:
//! - All: 23 = 22 historical + 1 live pending approval.
//! - Attention: 23 = pending request + 22 historical failures/interruptions.
//!   This is filter membership only; it does not claim all 23 need a decision
//!   now or that the historical runs are currently failing.
//! - Working / Ready / Inactive: 0.
//! - To review: 22 historical failed/interrupted, unreviewed runs. The live
//!   pending run is not completed/ended/failed/interrupted, so it is excluded.
//! - E Failed/interrupted runs: 22 historical; the live pending run is excluded.
//! - Attention + E: 22 historical; the live pending run is excluded.
//! - Present intervention: exactly one row (the live request) carries an open
//!   pending request, the Approval badge/attention context and asks for a
//!   decision. The 22 historical rows keep their outcome review context
//!   ("Run failed"/"Run interrupted"/"Inspect failure evidence").

use super::tests::{catalog, press, session, workspace_text};
use super::*;
use crate::workbench::{RequestEntry, RequestProof, WorkAnchor};
use agenturm_kernel::native_review::NativeRequestKind;
use crossterm::event::KeyCode;
use std::sync::mpsc;

/// Fixed future timestamp keeps relative age text deterministic ("<1m ago")
/// while selecting the History (and same-day Today) scope without wall clock.
const FIXED_BASE_NS: u64 = 4_000_000_000_000_000_000;
const DAY_NS: u64 = 86_400_000_000_000;
const HISTORICAL_PROJECT: &str = "/synthetic/ux32-historical-opencode";
const LIVE_PROJECT: &str = "/synthetic/ux32-live-queue";
const LIVE_SESSION: &str = "ux32-live-request-session";
const HISTORY_IDENTITY: &str = "ux32-classic-history";

fn at(seconds: u64) -> u64 {
    FIXED_BASE_NS + seconds * 1_000_000_000
}

fn historical_source(index: usize) -> &'static str {
    match index {
        0..=7 => "harness.opencode.ux32classic0",
        8..=15 => "harness.opencode.ux32classic1",
        _ => "harness.opencode.ux32classic2",
    }
}

/// Equivalent RecordedSession fixture for `ux32_fixtures.build_classic`
/// metadata: 16 failed runs (indices 0..16), 6 interrupted runs (16..22), and
/// one live Codex approval request in a separate project.
fn classic_rows() -> Vec<RecordedSession> {
    let mut rows = Vec::with_capacity(23);
    for index in 0..22 {
        let (state, reason, label) = if index < 16 {
            ("failed", "opencode_idle_failed", "failed")
        } else {
            ("interrupted", "opencode_idle_interrupted", "interrupted")
        };
        let mut row = session(
            historical_source(index),
            &format!("ses_ux32hist{index:02}"),
            state,
            None,
        );
        row.task_title = Some(format!("Historical {label} run {:02}", index + 1).into());
        row.reason = Some(reason.into());
        row.project_path = Some(HISTORICAL_PROJECT.into());
        row.project_origin = Some(ProjectOrigin::OperatorTaskWorkspace);
        row.updated_at_unix_ns = at(index as u64 * 5 + 2);
        row.turn_id = Some(format!("ux32-hist-turn-{index:02}"));
        row.history_identity = Some(HISTORY_IDENTITY.into());
        row.review_version = ReviewVersion {
            receipt_sequence: 7,
            retained_observations: 2,
        };
        row.reviewed = false;
        row.review_status_known = true;
        row.pending_status_known = true;
        rows.push(row);
    }

    let mut live = session("harness.codex.ux32live", LIVE_SESSION, "running", None);
    live.task_title = Some("Live approval needed".into());
    live.project_path = Some(LIVE_PROJECT.into());
    live.project_origin = Some(ProjectOrigin::OperatorTaskWorkspace);
    live.updated_at_unix_ns = at(202);
    live.turn_id = Some("ux32-live-turn".into());
    live.history_identity = Some(HISTORY_IDENTITY.into());
    live.pending_requests.push(RequestEntry {
        owner: WorkAnchor::from(&live),
        event_id: "ux32-live-approval".into(),
        revision: 1,
        timestamp: at(202),
        reason: "codex_approval_request".into(),
        kind: Some(NativeRequestKind::Approval),
        command: None,
        seen: false,
        proof: RequestProof {
            snapshot_id: live.snapshot_id,
            history_identity: live.history_identity.clone(),
        },
    });
    rows.push(live);
    rows
}

fn classic_catalog() -> SessionCatalog {
    let mut page = catalog(classic_rows());
    page.local_day = FIXED_BASE_NS..FIXED_BASE_NS + DAY_NS;
    page
}

fn classic_workspace() -> Workspace {
    let mut workspace = Workspace::new();
    workspace.agents.update(classic_catalog());
    workspace
}

fn visible_ids(workspace: &Workspace) -> Vec<String> {
    workspace
        .agents
        .visible
        .iter()
        .map(|item| {
            workspace.agents.catalog.as_ref().unwrap().sessions[item.index]
                .session_id
                .clone()
        })
        .collect()
}

fn select_session(workspace: &mut Workspace, session_id: &str) {
    let position = workspace
        .agents
        .visible
        .iter()
        .position(|item| {
            workspace.agents.catalog.as_ref().unwrap().sessions[item.index].session_id == session_id
        })
        .unwrap_or_else(|| panic!("{session_id} is not visible"));
    workspace.agents.selection.select(Some(position));
}

fn normalized_frame(workspace: &mut Workspace, width: u16, height: u16) -> String {
    // The plain-terminal active-tab marker (`>`) is a TERM=dumb-only
    // presentation aid; strip it so frozen frames are identical in every
    // test environment while preserving rendered spacing tokens.
    workspace_text(workspace, width, height)
        .lines()
        .map(|line| line.trim_end().replace('>', ""))
        .collect::<Vec<_>>()
        .join("\n")
}

/// FNV-1a fingerprint over the normalized TestBackend frame. Freezing this
/// value protects Classic layout, counts, chips, hints and selection; the
/// rendered frame is printed on mismatch for diagnosis.
fn frame_fingerprint(frame: &str) -> u64 {
    // Padding width differs by one cell when TERM=dumb adds the active-tab
    // marker; collapse whitespace runs only for the frozen fingerprint.
    let normalized = frame
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n");
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in normalized.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[test]
fn classic_fixture_presents_22_historical_runs_and_one_live_approval() {
    let workspace = classic_workspace();
    let rows = &workspace.agents.catalog.as_ref().unwrap().sessions;
    assert_eq!(rows.len(), 23);
    let failed = rows
        .iter()
        .filter(|row| row.state.as_deref() == Some("failed"))
        .count();
    let interrupted = rows
        .iter()
        .filter(|row| row.state.as_deref() == Some("interrupted"))
        .count();
    let pending: usize = rows.iter().map(|row| row.pending_requests.len()).sum();
    assert_eq!((failed, interrupted, pending), (16, 6, 1));

    let mut historical = 0;
    let mut live = 0;
    for row in rows {
        let is_live = row.session_id == LIVE_SESSION;
        let failed_run = failed_or_interrupted_run(row);
        let attention = Filter::Attention.accepts(row);
        let to_review = Filter::ToReview.accepts(row);
        let status = command_center::status(row);
        if is_live {
            live += 1;
            assert_eq!(row.pending_requests.len(), 1);
            assert_eq!(
                row.pending_requests[0].kind,
                Some(NativeRequestKind::Approval)
            );
            assert_eq!(row.state.as_deref(), Some("running"));
            assert!(attention);
            assert!(!to_review);
            assert!(!failed_run);
            assert_eq!(status.label(), Some("Approval"));
            assert_eq!(
                command_center::attention_context(row).as_deref(),
                Some("Approval requested · <1m ago")
            );
            assert_eq!(command_center::outcome_context(row), None);
        } else {
            historical += 1;
            assert!(row.pending_requests.is_empty());
            assert!(attention);
            assert!(to_review);
            assert!(failed_run);
            assert!(matches!(status.label(), Some("Failed" | "Interrupt")));
            assert_eq!(command_center::attention_context(row), None);
            assert!(command_center::outcome_context(row).is_some());
        }
    }
    assert_eq!((historical, live), (22, 1));

    let counts = |filter: Filter| rows.iter().filter(|row| filter.accepts(row)).count();
    assert_eq!(counts(Filter::All), 23);
    assert_eq!(counts(Filter::Attention), 23);
    assert_eq!(counts(Filter::Active), 0);
    assert_eq!(counts(Filter::Finished), 0);
    assert_eq!(counts(Filter::Inactive), 0);
    assert_eq!(counts(Filter::ToReview), 22);
    assert_eq!(
        rows.iter()
            .filter(|row| failed_or_interrupted_run(row))
            .count(),
        22
    );
}

#[test]
fn classic_filter_chips_and_footer_separate_membership_from_intervention() {
    let mut workspace = classic_workspace();
    let ids = visible_ids(&workspace);
    assert_eq!(ids.len(), 23);
    assert_eq!(
        workspace
            .agents
            .current()
            .map(|row| row.session_id.as_str()),
        Some(LIVE_SESSION),
        "pending request sorts ahead of historical failure rows"
    );

    let frame = normalized_frame(&mut workspace, 120, 36);
    for expected in [
        "[All 23]",
        "Attention 23",
        "To review 22",
        "E Failed/interrupted runs 22",
        "T Today 23",
        "[O History 23]",
        "23 shown · recorded states",
        "ux32-live-queue · 1 · Requests",
        "ux32-historical-opencode",
        "Historical interrupted run 22",
        " Approval",
        "Historical interrupted run 22",
        "Historical interrupted run 17",
        "Historical failed run 16",
        "Historical failed run 01",
        "Selected task",
        "Approval requested",
        "Next  Inspect open request",
    ] {
        assert!(frame.contains(expected), "missing {expected:?}:\n{frame}");
    }
    assert!(!frame.contains("Historical failed run 23"), "{frame}");
    assert!(!frame.contains("Historical failed run 17"), "{frame}");

    // Select an explicit historical failure row: it is review evidence, not a
    // current decision request, even though it is in the Attention filter.
    select_session(&mut workspace, "ses_ux32hist15");
    let frame = normalized_frame(&mut workspace, 120, 36);
    for expected in [
        "Historical failed run 16",
        "Failed",
        "Failure cause not recorded",
        "Next  Inspect failure evidence · s",
    ] {
        assert!(frame.contains(expected), "missing {expected:?}:\n{frame}");
    }
    assert!(!frame.contains("Next  Inspect open request"), "{frame}");
    assert!(!frame.contains("Approval requested"), "{frame}");

    // Interrupted historical row retains its distinct outcome review label.
    select_session(&mut workspace, "ses_ux32hist21");
    let frame = normalized_frame(&mut workspace, 120, 36);
    for expected in [
        "Historical interrupted run 22",
        "Interrupt",
        "Run interrupted — inspect",
        "Next  Inspect failure evidence · s",
    ] {
        assert!(frame.contains(expected), "missing {expected:?}:\n{frame}");
    }
}

#[test]
fn classic_attention_filter_includes_live_and_historical_while_e_filter_excludes_live() {
    let mut workspace = classic_workspace();
    let (sender, _requests) = mpsc::channel();

    // Attention alone: 23 = live pending + 22 historical.
    assert!(!press(&mut workspace, &sender, KeyCode::Char('!')));
    assert_eq!(workspace.agents.filter, Filter::Attention);
    assert_eq!(visible_ids(&workspace).len(), 23);
    assert!(visible_ids(&workspace).contains(&LIVE_SESSION.to_owned()));
    let frame = normalized_frame(&mut workspace, 120, 36);
    assert!(frame.contains("[Attention 23]"), "{frame}");
    assert!(frame.contains("23 shown"), "{frame}");
    assert!(frame.contains("Live approval needed"), "{frame}");

    // E narrows to historical failed/interrupted runs only: 22, no live.
    assert!(!press(&mut workspace, &sender, KeyCode::Char('E')));
    assert!(workspace.agents.failed_runs_only);
    let ids = visible_ids(&workspace);
    assert_eq!(ids.len(), 22);
    assert!(!ids.contains(&LIVE_SESSION.to_owned()));
    let frame = normalized_frame(&mut workspace, 120, 36);
    assert!(frame.contains("[Attention 22]"), "{frame}");
    assert!(frame.contains("[E Failed/interrupted runs 22]"), "{frame}");
    assert!(frame.contains("22 shown"), "{frame}");
    assert!(!frame.contains("Live approval needed"), "{frame}");
    assert!(frame.contains("Historical interrupted run 22"), "{frame}");

    // E toggles off independently, restoring 23 under Attention.
    assert!(!press(&mut workspace, &sender, KeyCode::Char('E')));
    assert!(!workspace.agents.failed_runs_only);
    assert_eq!(visible_ids(&workspace).len(), 23);

    // From All, E alone yields 22 historical and excludes the live request.
    assert!(!press(&mut workspace, &sender, KeyCode::Char('a')));
    assert_eq!(workspace.agents.filter, Filter::All);
    assert!(!workspace.agents.failed_runs_only);
    assert_eq!(visible_ids(&workspace).len(), 23);
    assert!(!press(&mut workspace, &sender, KeyCode::Char('E')));
    let ids = visible_ids(&workspace);
    assert_eq!(ids.len(), 22);
    assert!(ids.iter().all(|id| id.starts_with("ses_ux32hist")));
    let frame = normalized_frame(&mut workspace, 120, 36);
    assert!(frame.contains("[All 22]"), "{frame}");
    assert!(frame.contains("[E Failed/interrupted runs 22]"), "{frame}");
    assert!(frame.contains("22 shown"), "{frame}");
    assert!(!frame.contains("Live approval needed"), "{frame}");
}

#[test]
fn classic_tab_and_backtab_cycle_all_six_filters_with_expected_counts() {
    let mut workspace = classic_workspace();
    let (sender, _requests) = mpsc::channel();
    let expected = [
        (Filter::Attention, 23, "[Attention 23]"),
        (Filter::Active, 0, "[Working 0]"),
        (Filter::Finished, 0, "[Ready 0]"),
        (Filter::Inactive, 0, "[Inactive 0]"),
        (Filter::ToReview, 22, "[To review 22]"),
        (Filter::All, 23, "[All 23]"),
    ];
    for (filter, visible, chip) in expected {
        assert!(!press(&mut workspace, &sender, KeyCode::Tab));
        assert_eq!(workspace.agents.filter, filter);
        assert_eq!(visible_ids(&workspace).len(), visible);
        let frame = normalized_frame(&mut workspace, 120, 36);
        assert!(frame.contains(chip), "{filter:?} missing {chip}:\n{frame}");
        assert!(
            frame.contains(&format!("{visible} shown")),
            "{filter:?} missing {visible} shown:\n{frame}"
        );
        match filter {
            Filter::Attention | Filter::All => {
                assert!(frame.contains("Live approval needed"), "{frame}");
            }
            Filter::ToReview => {
                assert!(!frame.contains("Live approval needed"), "{frame}");
                assert!(frame.contains("Historical failed run 16"), "{frame}");
                assert!(frame.contains("E Failed/interrupted runs 22"), "{frame}");
            }
            _ => {
                assert!(frame.contains("No sessions match these filters"), "{frame}");
                assert!(!frame.contains("Selected task"), "{frame}");
                assert!(!frame.contains("E Failed/interrupted runs"), "{frame}");
            }
        }
    }
    for filter in [
        Filter::ToReview,
        Filter::Inactive,
        Filter::Finished,
        Filter::Active,
        Filter::Attention,
        Filter::All,
    ] {
        assert!(!press(&mut workspace, &sender, KeyCode::BackTab));
        assert_eq!(workspace.agents.filter, filter);
    }
}

#[test]
fn classic_shortcuts_reset_time_grouping_and_preserve_selection() {
    let mut workspace = classic_workspace();
    let (sender, _requests) = mpsc::channel();

    // Selection survives Tab/BackTab, E, Y/! and refresh when still visible.
    select_session(&mut workspace, "ses_ux32hist10");
    let selected = workspace.agents.current().unwrap().clone();
    assert_eq!(selected.session_id, "ses_ux32hist10");
    assert!(!press(&mut workspace, &sender, KeyCode::Tab));
    assert_eq!(workspace.agents.filter, Filter::Attention);
    assert_eq!(workspace.agents.current(), Some(&selected));
    assert!(!press(&mut workspace, &sender, KeyCode::BackTab));
    assert_eq!(workspace.agents.filter, Filter::All);
    assert_eq!(workspace.agents.current(), Some(&selected));
    assert!(!press(&mut workspace, &sender, KeyCode::Char('E')));
    assert!(workspace.agents.failed_runs_only);
    assert_eq!(workspace.agents.current(), Some(&selected));
    assert!(!press(&mut workspace, &sender, KeyCode::Char('E')));
    assert!(!workspace.agents.failed_runs_only);
    assert_eq!(workspace.agents.current(), Some(&selected));
    assert!(!press(&mut workspace, &sender, KeyCode::Char('Y')));
    assert_eq!(workspace.agents.filter, Filter::ToReview);
    assert_eq!(workspace.agents.current(), Some(&selected));
    assert!(!press(&mut workspace, &sender, KeyCode::Char('!')));
    assert_eq!(workspace.agents.filter, Filter::Attention);
    assert_eq!(workspace.agents.current(), Some(&selected));

    // Refresh with the same exact owner identity keeps selection.
    workspace.agents.update(classic_catalog());
    assert_eq!(workspace.agents.current(), Some(&selected));
    assert!(!workspace.agents.lost_selection);

    // T/O and G retain the selected exact owner; reset a restores filters,
    // time, scope and E while keeping the selected row (still in All).
    assert!(!press(&mut workspace, &sender, KeyCode::Char('T')));
    assert_eq!(workspace.agents.time_scope, TimeScope::Today);
    assert_eq!(visible_ids(&workspace).len(), 23);
    assert_eq!(workspace.agents.current(), Some(&selected));
    assert!(!press(&mut workspace, &sender, KeyCode::Char('O')));
    assert_eq!(workspace.agents.time_scope, TimeScope::History);
    assert!(!press(&mut workspace, &sender, KeyCode::Char('G')));
    assert_eq!(workspace.agents.grouping, command_center::Grouping::Source);
    assert_eq!(workspace.agents.current(), Some(&selected));
    assert!(!press(&mut workspace, &sender, KeyCode::Char('G')));
    assert_eq!(workspace.agents.grouping, command_center::Grouping::None);
    assert_eq!(workspace.agents.current(), Some(&selected));
    assert!(!press(&mut workspace, &sender, KeyCode::Char('G')));
    assert_eq!(workspace.agents.grouping, command_center::Grouping::Project);
    assert!(!press(&mut workspace, &sender, KeyCode::Char('E')));
    assert!(!press(&mut workspace, &sender, KeyCode::Char('Y')));
    assert!(!press(&mut workspace, &sender, KeyCode::Char('/')));
    for ch in "hist".chars() {
        assert!(!press(&mut workspace, &sender, KeyCode::Char(ch)));
    }
    assert!(workspace.agents.editing);
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    assert!(!workspace.agents.editing);
    assert_eq!(workspace.agents.search, "hist");
    assert_eq!(visible_ids(&workspace).len(), 22);
    assert_eq!(workspace.agents.current(), Some(&selected));
    assert!(!press(&mut workspace, &sender, KeyCode::Char('a')));
    assert_eq!(workspace.agents.filter, Filter::All);
    assert_eq!(workspace.agents.time_scope, TimeScope::History);
    assert!(!workspace.agents.failed_runs_only);
    assert!(workspace.agents.search.is_empty());
    assert!(workspace.agents.session_scope.is_none());
    assert!(!workspace.agents.subtree_scope);
    assert_eq!(visible_ids(&workspace).len(), 23);
    assert_eq!(workspace.agents.current(), Some(&selected));

    // Selecting the live pending request then narrowing with E loses it:
    // selection falls back to the nearest remaining historical row and the
    // next refresh preserves that historical selection.
    assert!(!press(&mut workspace, &sender, KeyCode::Char('a')));
    select_session(&mut workspace, LIVE_SESSION);
    let live = workspace.agents.current().unwrap().clone();
    assert_eq!(live.session_id, LIVE_SESSION);
    assert!(!press(&mut workspace, &sender, KeyCode::Char('E')));
    assert!(workspace.agents.lost_selection);
    let fallback = workspace.agents.current().unwrap();
    assert_ne!(fallback.session_id, LIVE_SESSION);
    assert!(fallback.session_id.starts_with("ses_ux32hist"));
    assert_eq!(visible_ids(&workspace).len(), 22);
    let fallback = fallback.clone();
    assert!(!press(&mut workspace, &sender, KeyCode::Char('E')));
    assert_eq!(workspace.agents.current(), Some(&fallback));
    assert!(!workspace.agents.lost_selection);
}

#[test]
fn classic_frames_are_frozen_at_verified_sizes_with_fixed_fixture() {
    // Expected FNV-1a fingerprints of the normalized TestBackend frames.
    // Classic product files are unchanged from baseline 8aca4fb4; these
    // values freeze layout, counts, chips, hints, footer and selection.
    let mut workspace = classic_workspace();
    let mut frames = vec![
        ("120x36 All", normalized_frame(&mut workspace, 120, 36)),
        ("80x24 All", normalized_frame(&mut workspace, 80, 24)),
        ("60x18 All", normalized_frame(&mut workspace, 60, 18)),
        ("160x48 All", normalized_frame(&mut workspace, 160, 48)),
    ];
    let (sender, _requests) = mpsc::channel();
    assert!(!press(&mut workspace, &sender, KeyCode::Char('!')));
    frames.push((
        "120x36 Attention",
        normalized_frame(&mut workspace, 120, 36),
    ));
    assert!(!press(&mut workspace, &sender, KeyCode::Char('E')));
    frames.push((
        "120x36 Attention+E",
        normalized_frame(&mut workspace, 120, 36),
    ));
    assert!(!press(&mut workspace, &sender, KeyCode::Char('Y')));
    frames.push((
        "120x36 To review+E",
        normalized_frame(&mut workspace, 120, 36),
    ));
    let expected = [
        0x49e2_75f9_49f3_a25c_u64,
        0x2864_706a_3bda_ab34,
        0x77c8_3c98_31d6_eb62,
        0x00cf_d737_63f0_e6a0,
        0x278c_f3ef_c96f_a222,
        0x4db9_1cfc_74f5_a97d,
        0x532f_52ac_ecce_14ab,
    ];
    for ((label, frame), expected_hash) in frames.iter().zip(expected) {
        assert_eq!(
            frame_fingerprint(frame),
            expected_hash,
            "{label} frame:\n{frame}"
        );
    }
}

#[test]
fn classic_pending_request_age_context_is_fixed_and_only_live_row_has_it() {
    let workspace = classic_workspace();
    let rows = &workspace.agents.catalog.as_ref().unwrap().sessions;
    let live = rows
        .iter()
        .find(|row| row.session_id == LIVE_SESSION)
        .unwrap();
    assert_eq!(
        command_center::attention_context(live).as_deref(),
        Some("Approval requested · <1m ago")
    );
    assert_eq!(
        command_center::outcome_context(live),
        None,
        "a pending request is current attention, not a recorded failed outcome"
    );
    for row in rows.iter().filter(|row| row.session_id != LIVE_SESSION) {
        assert_eq!(command_center::attention_context(row), None);
        assert_eq!(row.pending_requests.len(), 0);
        let outcome = command_center::outcome_context(row).unwrap();
        assert!(!outcome.contains("Approval"), "{outcome}");
    }
}
