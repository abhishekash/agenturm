#![cfg(any(target_os = "linux", target_os = "macos"))]

//! Synthetic P-003 Codex fixture exercised through the D-008 store boundary
//! and the Codex harness typed projection contract. This is component coverage
//! only; D-010 owns shared app registration and assembled Darwin roster wiring.

#[path = "support/macos_fixtures.rs"]
#[allow(dead_code)]
mod macos_fixtures;

use agenturm_codex_harness::{
    CodexSessionMetadata, ObservedCodexRow, SessionOwner, StateThreadMetadata, TitleSource,
    normalize_rollout_path, parse_rollout_header, parse_session_index, project_codex_sessions,
    rollout_source_id,
};
use agenturm_store::{CodexThreadMetadata, read_codex_thread_metadata};
use macos_fixtures::*;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

fn map_state(rows: BTreeMap<String, CodexThreadMetadata>) -> BTreeMap<String, StateThreadMetadata> {
    rows.into_iter()
        .map(|(id, row)| {
            (
                id,
                StateThreadMetadata {
                    rollout_path: row.rollout_path,
                    title: row.title,
                    name: row.name,
                    cwd: row.cwd,
                    agent_nickname: row.agent_nickname,
                    agent_role: row.agent_role,
                    agent_path: row.agent_path,
                    model_provider: row.model_provider,
                    updated_at_ms: row.updated_at_ms,
                },
            )
        })
        .collect()
}

fn first_jsonl_line(path: &Path) -> Vec<u8> {
    let raw = fs::read(path).expect("read synthetic rollout");
    let end = raw
        .iter()
        .position(|byte| *byte == b'\n')
        .map_or(raw.len(), |index| index + 1);
    raw[..end].to_vec()
}

fn codex_fixture_state(fixture: &FixtureRoot) -> BTreeMap<String, StateThreadMetadata> {
    let requested = BTreeSet::from([CODEX_SESSION.to_owned()]);
    let state =
        read_codex_thread_metadata(&fixture.home().join(".codex/state_5.sqlite"), &requested)
            .expect("read D-008 synthetic Codex state");
    map_state(state)
}

fn metadata_without_prompt(metadata: &CodexSessionMetadata) -> String {
    format!("{metadata:?}")
}

#[test]
fn codex_p003_fixture_projects_explicit_state_name_and_project_through_d008() {
    let fixture = FixtureRoot::build();
    let provider = fixture.provider("codex");
    assert_eq!(provider.session_id, CODEX_SESSION);
    assert_eq!(provider.title, Some(CODEX_TITLE));

    let rollout = fixture.source_root("codex");
    let header = parse_rollout_header(&first_jsonl_line(&rollout))
        .expect("fixture rollout has a verified session_meta header");
    assert_eq!(header.session_id, CODEX_SESSION);
    assert_eq!(header.worker_id, None);
    assert_eq!(
        header.workspace.as_deref(),
        Some(fixture.workspace().to_string_lossy().as_ref())
    );
    assert_eq!(header.model_provider.as_deref(), Some("fixture-provider"));

    let codex_home = fixture.home().join(".codex");
    let requested = BTreeSet::from([CODEX_SESSION.to_owned()]);
    let index = parse_session_index(
        &fs::read(codex_home.join("session_index.jsonl")).expect("read fixture index"),
        &requested,
    )
    .expect("fixture index is bounded and complete");
    assert_eq!(
        index.get(CODEX_SESSION).map(|entry| entry.title.as_str()),
        Some("Codex index title")
    );
    let state = codex_fixture_state(&fixture);
    let state_row = &state[CODEX_SESSION];
    assert_eq!(state_row.name.as_deref(), Some(CODEX_TITLE));
    assert!(state_row.title.is_none());
    let updated_at_ms = state_row.updated_at_ms.expect("fixture state clock");

    let codex_owner = SessionOwner {
        source_id: provider.source_id.to_owned(),
        session_id: CODEX_SESSION.to_owned(),
        worker_id: None,
    };
    // The same session ID from another provider stays source-scoped.
    let claude_owner = SessionOwner {
        source_id: fixture.provider("claude").source_id.to_owned(),
        session_id: CODEX_SESSION.to_owned(),
        worker_id: None,
    };
    let page = vec![codex_owner.clone(), claude_owner];
    let row = ObservedCodexRow {
        owner: codex_owner.clone(),
        rollout_path: Some(rollout.clone()),
        header: Some(header.clone()),
        native_updated_at_unix_ns: None,
    };
    let projected = project_codex_sessions(&agenturm_codex_harness::CodexProjectionInput {
        authorized_home: Some(&codex_home),
        page: &page,
        rows: std::slice::from_ref(&row),
        state: &state,
        index: Some(&index),
    });
    assert_eq!(projected.len(), 1);
    let metadata = &projected[&codex_owner];
    assert_eq!(metadata.title.as_deref(), Some(CODEX_TITLE));
    assert_eq!(metadata.title_source, Some(TitleSource::StateName));
    assert_eq!(
        metadata.workspace.as_deref(),
        Some(fixture.workspace().to_string_lossy().as_ref())
    );
    assert_eq!(metadata.model_provider.as_deref(), Some("fixture-provider"));
    assert_eq!(
        metadata.updated_at_unix_ns,
        Some(updated_at_ms as u64 * 1_000_000)
    );
    let rendered = metadata_without_prompt(metadata);
    assert!(
        !rendered.contains(CODEX_SENTINEL) && !rendered.contains(CODEX_PROMPT),
        "prompt text must never enter projected metadata: {rendered}"
    );

    // A foreign owner session ID is rejected even with the fixture header.
    let foreign_owner = SessionOwner {
        session_id: "foreign-session".into(),
        ..codex_owner.clone()
    };
    let foreign_row = ObservedCodexRow {
        owner: foreign_owner.clone(),
        ..row.clone()
    };
    let projected = project_codex_sessions(&agenturm_codex_harness::CodexProjectionInput {
        authorized_home: Some(&codex_home),
        page: std::slice::from_ref(&foreign_owner),
        rows: std::slice::from_ref(&foreign_row),
        state: &state,
        index: Some(&index),
    });
    assert!(projected.is_empty());
    assert!(!projected.contains_key(&foreign_owner));

    // Retained missing-rollout binding works only under the authorized home
    // and exact normalized rollout path/source identity.
    let normalized = normalize_rollout_path(rollout.to_str().expect("UTF-8 fixture path"))
        .expect("normalized fixture path");
    let retained_owner = SessionOwner {
        source_id: rollout_source_id(&normalized).expect("derived source ID"),
        session_id: CODEX_SESSION.to_owned(),
        worker_id: None,
    };
    let retained_row = ObservedCodexRow {
        owner: retained_owner.clone(),
        rollout_path: None,
        header: None,
        native_updated_at_unix_ns: None,
    };
    let projected = project_codex_sessions(&agenturm_codex_harness::CodexProjectionInput {
        authorized_home: Some(&codex_home),
        page: std::slice::from_ref(&retained_owner),
        rows: std::slice::from_ref(&retained_row),
        state: &state,
        index: Some(&index),
    });
    assert_eq!(
        projected[&retained_owner].title.as_deref(),
        Some(CODEX_TITLE)
    );
    let foreign_home = fixture.root().join("foreign-codex-home");
    let projected = project_codex_sessions(&agenturm_codex_harness::CodexProjectionInput {
        authorized_home: Some(&foreign_home),
        page: std::slice::from_ref(&retained_owner),
        rows: std::slice::from_ref(&retained_row),
        state: &state,
        index: Some(&index),
    });
    assert!(projected.is_empty());
}

#[test]
fn codex_prompt_like_first_user_message_is_suppressed_and_verified_rename_still_projects() {
    let fixture = FixtureRoot::build();
    let codex_home = fixture.home().join(".codex");
    let rollout = fixture.source_root("codex");
    {
        let db = rusqlite::Connection::open(codex_home.join("state_5.sqlite"))
            .expect("open synthetic Codex state");
        db.execute(
            "UPDATE threads SET name=NULL, title=?1, first_user_message=?1 WHERE id=?2",
            rusqlite::params![CODEX_PROMPT, CODEX_SESSION],
        )
        .expect("make state title prompt-derived");
    }
    fs::remove_file(codex_home.join("session_index.jsonl")).expect("remove fixture index");

    let header = parse_rollout_header(&first_jsonl_line(&rollout)).expect("fixture header");
    let state = codex_fixture_state(&fixture);
    let state_row = &state[CODEX_SESSION];
    assert!(
        state_row.title.is_none() && state_row.name.is_none(),
        "D-008 must suppress a title equal to first_user_message"
    );
    let owner = SessionOwner {
        source_id: "harness.codex".into(),
        session_id: CODEX_SESSION.into(),
        worker_id: None,
    };
    let row = ObservedCodexRow {
        owner: owner.clone(),
        rollout_path: Some(rollout),
        header: Some(header.clone()),
        native_updated_at_unix_ns: None,
    };
    let projected = project_codex_sessions(&agenturm_codex_harness::CodexProjectionInput {
        authorized_home: Some(&codex_home),
        page: std::slice::from_ref(&owner),
        rows: std::slice::from_ref(&row),
        state: &state,
        index: None,
    });
    let metadata = &projected[&owner];
    assert!(metadata.title.is_none());
    assert_eq!(
        metadata.workspace.as_deref(),
        Some(fixture.workspace().to_string_lossy().as_ref())
    );
    let rendered = metadata_without_prompt(metadata);
    assert!(
        !rendered.contains(CODEX_SENTINEL) && !rendered.contains(CODEX_PROMPT),
        "prompt-like state content must not escape as a label: {rendered}"
    );

    // A later explicit index rename is still a verified label; prompt-like
    // state text remains suppressed.
    let requested = BTreeSet::from([CODEX_SESSION.to_owned()]);
    let renamed = format!(
        "{}\n",
        json!({
            "id": CODEX_SESSION,
            "thread_name": "Verified index rename",
            "updated_at": "2026-11-20T12:00:03Z",
        })
    );
    let index = parse_session_index(renamed.as_bytes(), &requested).expect("bounded index");
    let projected = project_codex_sessions(&agenturm_codex_harness::CodexProjectionInput {
        authorized_home: Some(&codex_home),
        page: std::slice::from_ref(&owner),
        rows: std::slice::from_ref(&row),
        state: &state,
        index: Some(&index),
    });
    let metadata = &projected[&owner];
    assert_eq!(metadata.title.as_deref(), Some("Verified index rename"));
    assert_eq!(metadata.title_source, Some(TitleSource::Index));
    assert!(!metadata_without_prompt(metadata).contains(CODEX_SENTINEL));
    assert!(!metadata_without_prompt(metadata).contains(CODEX_PROMPT));
}
