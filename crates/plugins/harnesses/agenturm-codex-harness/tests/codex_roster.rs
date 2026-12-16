use agenturm_codex_harness::{
    CodexProjectionInput, CodexSessionMetadata, MAX_FIELD_BYTES, MAX_HEADER_BYTES, MAX_INDEX_BYTES,
    MAX_INDEX_RECORD_BYTES, ObservedCodexRow, RolloutHeader, SessionOwner, StateThreadMetadata,
    TitleSource, normalize_rollout_path, parse_rollout_header, parse_session_index,
    project_codex_sessions, rollout_source_id,
};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

fn owner(source: &str, session: &str) -> SessionOwner {
    SessionOwner {
        source_id: source.to_owned(),
        session_id: session.to_owned(),
        worker_id: None,
    }
}

fn parse_header(id: &str, fields: serde_json::Value) -> RolloutHeader {
    let mut payload = json!({"id": id});
    if let serde_json::Value::Object(fields) = fields {
        for (key, value) in fields {
            payload[key] = value;
        }
    }
    let raw = format!(
        "{}\n",
        json!({"type": "session_meta", "timestamp": "2026-11-20T12:00:00Z", "payload": payload})
    );
    parse_rollout_header(raw.as_bytes()).expect("valid synthetic header")
}

fn metadata_state(rollout_path: &str) -> StateThreadMetadata {
    StateThreadMetadata {
        rollout_path: Some(rollout_path.to_owned()),
        ..Default::default()
    }
}

fn requested(ids: &[&str]) -> BTreeSet<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}

fn project<'a>(
    authorized_home: Option<&'a Path>,
    page: &'a [SessionOwner],
    rows: &'a [ObservedCodexRow],
    state: &'a BTreeMap<String, StateThreadMetadata>,
    index: Option<&'a agenturm_codex_harness::SessionIndex>,
) -> BTreeMap<SessionOwner, CodexSessionMetadata> {
    project_codex_sessions(&CodexProjectionInput {
        authorized_home,
        page,
        rows,
        state,
        index,
    })
}

#[test]
fn explicit_state_metadata_wins_rich_fields_and_preserves_owner_key() {
    let home = Path::new("/authorized/codex");
    let path = "/authorized/codex/sessions/thread.jsonl";
    let row_owner = SessionOwner {
        source_id: "harness.codex.source-a".into(),
        session_id: "thread-1".into(),
        worker_id: None,
    };
    let header = parse_header(
        "thread-1",
        json!({
            "cwd": "/work/header",
            "model_provider": "header-provider",
            "agent_nickname": "HeaderNick",
            "agent_role": "HeaderRole",
            "agent_path": "agents/header",
        }),
    );
    let mut state_row = metadata_state(path);
    state_row.name = Some("  Explicit name  ".into());
    state_row.title = Some("Older state title".into());
    state_row.cwd = Some("/work/state".into());
    state_row.agent_nickname = Some("Faraday".into());
    state_row.agent_role = Some("Backend reviewer".into());
    state_row.agent_path = Some("root/agent".into());
    state_row.model_provider = Some("state-provider".into());
    state_row.updated_at_ms = Some(2_000);
    let state = BTreeMap::from([("thread-1".to_owned(), state_row)]);
    let index = parse_session_index(
        br#"{"id":"thread-1","thread_name":"Old index","updated_at":"1970-01-01T00:00:01Z"}
"#,
        &requested(&["thread-1"]),
    )
    .unwrap();
    let row = ObservedCodexRow {
        owner: row_owner.clone(),
        rollout_path: Some(PathBuf::from(path)),
        header: Some(header),
        native_updated_at_unix_ns: Some(111),
    };
    let page = vec![row_owner.clone()];
    let projected = project(Some(home), &page, &[row], &state, Some(&index));
    assert_eq!(projected.len(), 1);
    let metadata = &projected[&row_owner];
    assert_eq!(metadata.title.as_deref(), Some("Explicit name"));
    assert_eq!(metadata.title_source, Some(TitleSource::StateName));
    assert_eq!(metadata.workspace.as_deref(), Some("/work/state"));
    assert_eq!(metadata.agent_name.as_deref(), Some("Faraday"));
    assert_eq!(metadata.agent_role.as_deref(), Some("Backend reviewer"));
    assert_eq!(metadata.agent_path.as_deref(), Some("root/agent"));
    assert_eq!(metadata.model_provider.as_deref(), Some("state-provider"));
    assert_eq!(metadata.updated_at_unix_ns, Some(2_000_000_000));
    assert!(!metadata.partial_title);

    // Invalid/control state name degrades to the verified title; absent state
    // fields fall back to the verified header rather than dropping metadata.
    let fallback_owner = owner("harness.codex.source-a", "thread-2");
    let fallback_path = "/authorized/codex/sessions/thread-2.jsonl";
    let fallback_header = parse_header(
        "thread-2",
        json!({
            "cwd": "/work/header",
            "model_provider": "header-provider",
            "agent_nickname": "HeaderNick",
            "agent_role": "HeaderRole",
            "agent_path": "agents/header",
        }),
    );
    let mut fallback_state = metadata_state(fallback_path);
    fallback_state.name = Some("bad\u{1b}[31m".into());
    fallback_state.title = Some("Verified title".into());
    fallback_state.updated_at_ms = Some(500);
    let state = BTreeMap::from([("thread-2".to_owned(), fallback_state)]);
    let fallback_row = ObservedCodexRow {
        owner: fallback_owner.clone(),
        rollout_path: Some(PathBuf::from(fallback_path)),
        header: Some(fallback_header),
        native_updated_at_unix_ns: Some(222),
    };
    let projected = project(
        Some(home),
        std::slice::from_ref(&fallback_owner),
        &[fallback_row],
        &state,
        None,
    );
    let metadata = &projected[&fallback_owner];
    assert_eq!(metadata.title.as_deref(), Some("Verified title"));
    assert_eq!(metadata.title_source, Some(TitleSource::StateTitle));
    assert_eq!(metadata.workspace.as_deref(), Some("/work/header"));
    assert_eq!(metadata.agent_name.as_deref(), Some("HeaderNick"));
    assert_eq!(metadata.agent_role.as_deref(), Some("HeaderRole"));
    assert_eq!(metadata.agent_path.as_deref(), Some("agents/header"));
    assert_eq!(metadata.model_provider.as_deref(), Some("header-provider"));
    assert_eq!(metadata.updated_at_unix_ns, Some(500_000_000));
}

#[test]
fn bounded_index_rename_changes_title_without_relabelling_or_replacing_identity() {
    let home = Path::new("/authorized/codex");
    let path = "/authorized/codex/sessions/renamed.jsonl";
    let row_owner = owner("harness.codex.source-a", "thread-rename");
    let header = parse_header("thread-rename", json!({"cwd": "/work/header"}));
    let mut state_row = metadata_state(path);
    state_row.title = Some("Initial state title".into());
    state_row.updated_at_ms = Some(1_000);
    let mut state = BTreeMap::from([("thread-rename".to_owned(), state_row)]);
    let row = ObservedCodexRow {
        owner: row_owner.clone(),
        rollout_path: Some(PathBuf::from(path)),
        header: Some(header),
        native_updated_at_unix_ns: None,
    };
    let page = vec![row_owner.clone()];

    let first = parse_session_index(
        br#"{"id":"thread-rename","thread_name":"First rename","updated_at":"1970-01-01T00:00:02Z"}
"#,
        &requested(&["thread-rename"]),
    )
    .unwrap();
    let first_projection = project(
        Some(home),
        &page,
        std::slice::from_ref(&row),
        &state,
        Some(&first),
    );
    assert_eq!(
        first_projection[&row_owner].title.as_deref(),
        Some("First rename")
    );
    assert_eq!(
        first_projection[&row_owner].title_source,
        Some(TitleSource::Index)
    );

    let changed = parse_session_index(
        concat!(
            r#"{"id":"thread-rename","thread_name":"First rename","updated_at":"1970-01-01T00:00:02Z"}"#,
            "\n",
            r#"{"id":"thread-rename","thread_name":"Changed index rename","updated_at":"1970-01-01T00:00:03Z"}"#,
            "\n",
        )
        .as_bytes(),
        &requested(&["thread-rename"]),
    )
    .unwrap();
    let changed_projection = project(
        Some(home),
        &page,
        std::slice::from_ref(&row),
        &state,
        Some(&changed),
    );
    assert_eq!(
        changed_projection[&row_owner].title.as_deref(),
        Some("Changed index rename")
    );
    assert_eq!(
        changed_projection.keys().collect::<Vec<_>>(),
        first_projection.keys().collect::<Vec<_>>()
    );

    // An older index entry cannot overwrite the newer explicit state title.
    let stale = parse_session_index(
        br#"{"id":"thread-rename","thread_name":"Stale rename","updated_at":"1970-01-01T00:00:00Z"}
"#,
        &requested(&["thread-rename"]),
    )
    .unwrap();
    let stale_projection = project(
        Some(home),
        &page,
        std::slice::from_ref(&row),
        &state,
        Some(&stale),
    );
    assert_eq!(
        stale_projection[&row_owner].title.as_deref(),
        Some("Initial state title")
    );
    state.get_mut("thread-rename").unwrap().title = None;
    let untitled_stale = project(
        Some(home),
        &page,
        std::slice::from_ref(&row),
        &state,
        Some(&stale),
    );
    assert_eq!(
        untitled_stale[&row_owner].title.as_deref(),
        Some("Stale rename")
    );
    assert_eq!(
        untitled_stale[&row_owner].title_source,
        Some(TitleSource::Index)
    );
    state.get_mut("thread-rename").unwrap().title = Some("Initial state title".into());

    // Same timestamp with conflicting names is ambiguous: no index entry, so
    // the explicit state title remains and an untitled state row stays untitled.
    let ambiguous = parse_session_index(
        concat!(
            r#"{"id":"thread-rename","thread_name":"One name","updated_at":"1970-01-01T00:00:03Z"}"#,
            "\n",
            r#"{"id":"thread-rename","thread_name":"Another name","updated_at":"1970-01-01T00:00:03Z"}"#,
            "\n",
        )
        .as_bytes(),
        &requested(&["thread-rename"]),
    )
    .unwrap();
    assert!(ambiguous.is_empty());
    let ambiguous_projection = project(
        Some(home),
        &page,
        std::slice::from_ref(&row),
        &state,
        Some(&ambiguous),
    );
    assert_eq!(
        ambiguous_projection[&row_owner].title.as_deref(),
        Some("Initial state title")
    );
    state.get_mut("thread-rename").unwrap().title = None;
    let untitled = project(
        Some(home),
        &page,
        std::slice::from_ref(&row),
        &state,
        Some(&ambiguous),
    );
    assert!(untitled[&row_owner].title.is_none());

    // Equal timestamp and equal name is not ambiguous.
    let same = parse_session_index(
        concat!(
            r#"{"id":"thread-rename","thread_name":"Same name","updated_at":"1970-01-01T00:00:03Z"}"#,
            "\n",
            r#"{"id":"thread-rename","thread_name":"Same name","updated_at":"1970-01-01T00:00:03Z"}"#,
            "\n",
        )
        .as_bytes(),
        &requested(&["thread-rename"]),
    )
    .unwrap();
    assert_eq!(same.get("thread-rename").unwrap().title, "Same name");
}

#[test]
fn index_parser_enforces_bounds_requested_ids_and_safe_titles() {
    let raw = concat!(
        "not-json\n",
        r#"{"id":"foreign","thread_name":"Foreign name","updated_at":"1970-01-01T00:00:09Z"}"#,
        "\n",
        r#"{"id":"wanted","thread_name":"Valid title","updated_at":"not-a-time"}"#,
        "\n",
        r#"{"id":"wanted","thread_name":"  Safe title  ","updated_at":"1970-01-01T00:00:02Z"}"#,
        "\n",
        r#"{"id":"wanted","thread_name":"Unsafe\u001b[31m","updated_at":"1970-01-01T00:00:03Z"}"#,
        "\n",
    );
    let parsed = parse_session_index(raw.as_bytes(), &requested(&["wanted"])).unwrap();
    assert!(parsed.is_empty());
    // The newer unsafe rename replaces the earlier title and is then omitted.
    assert!(parsed.get("wanted").is_none());

    let parsed = parse_session_index(
        r#"{"id":"wanted","thread_name":"  Safe   title  ","updated_at":"1970-01-01T00:00:02Z"}"#
            .as_bytes(),
        &requested(&["wanted"]),
    );
    // Missing final newline invalidates the bounded index.
    assert!(parsed.is_none());

    let parsed = parse_session_index(
        concat!(
            r#"{"id":"wanted","thread_name":"  Safe   title  ","updated_at":"1970-01-01T00:00:02Z"}"#,
            "\n",
        )
        .as_bytes(),
        &requested(&["wanted"]),
    )
    .unwrap();
    assert_eq!(parsed.get("wanted").unwrap().title, "Safe   title");

    let long_line = format!(
        r#"{{"id":"wanted","thread_name":"{}","updated_at":"1970-01-01T00:00:02Z"}}"#,
        "x".repeat(MAX_INDEX_RECORD_BYTES)
    );
    assert!(parse_session_index(long_line.as_bytes(), &requested(&["wanted"])).is_none());
    let oversized = vec![b'\n'; MAX_INDEX_BYTES as usize + 1];
    assert!(parse_session_index(&oversized, &requested(&["wanted"])).is_none());
    assert!(
        parse_session_index(&[], &requested(&["wanted"]))
            .unwrap()
            .is_empty()
    );

    // A long valid title truncates at a grapheme boundary after sanitizing.
    let long_title = "界e\u{301}".repeat(70);
    let raw = format!(
        "{}\n",
        json!({"id": "wanted", "thread_name": long_title, "updated_at": "1970-01-01T00:00:02Z"})
    );
    let parsed = parse_session_index(raw.as_bytes(), &requested(&["wanted"])).unwrap();
    let title = &parsed.get("wanted").unwrap().title;
    assert!(title.len() <= 256 && title.ends_with('…'));
    assert!(long_title.starts_with(title.trim_end_matches('…')));
}

#[test]
fn rollout_header_parser_is_bounded_and_rejects_bad_identity_and_unsafe_fields() {
    let valid = parse_rollout_header(
        br#"{"type":"session_meta","payload":{"id":"thread-1","cwd":"/work/a","model_provider":"local","agent_nickname":"Scout","agent_role":"Reviewer","agent_path":"root/a"}}"#,
    )
    .unwrap();
    assert_eq!(valid.session_id, "thread-1");
    assert_eq!(valid.session_root_id, "thread-1");
    assert_eq!(valid.worker_id, None);
    assert_eq!(valid.workspace.as_deref(), Some("/work/a"));
    assert_eq!(valid.model_provider.as_deref(), Some("local"));
    assert_eq!(valid.agent_nickname.as_deref(), Some("Scout"));
    assert_eq!(valid.agent_role.as_deref(), Some("Reviewer"));
    assert_eq!(valid.agent_path.as_deref(), Some("root/a"));

    let subagent = parse_rollout_header(
        br#"{"type":"session_meta","payload":{"id":"child-1","session_id":"root-1"}}"#,
    )
    .unwrap();
    assert_eq!(subagent.session_id, "child-1");
    assert_eq!(subagent.session_root_id, "root-1");
    assert_eq!(subagent.worker_id.as_deref(), Some("child-1"));

    // A non-string optional root/session ID is ignored like existing evidence.
    let wrong_type_root = parse_rollout_header(
        br#"{"type":"session_meta","payload":{"id":"thread-1","session_id":7,"cwd":42}}"#,
    )
    .unwrap();
    assert_eq!(wrong_type_root.session_root_id, "thread-1");
    assert!(wrong_type_root.workspace.is_none());

    assert!(parse_rollout_header(br#"{"type":"event_msg","payload":{"id":"thread-1"}}"#).is_none());
    assert!(
        parse_rollout_header(br#"{"type":"session_meta","payload":{"id":"../private"}}"#).is_none()
    );
    assert!(
        parse_rollout_header(br#"{"type":"session_meta","payload":{"id":"bad id"}}"#).is_none()
    );
    assert!(parse_rollout_header(b"").is_none());
    assert!(parse_rollout_header(&vec![b' '; MAX_HEADER_BYTES + 1]).is_none());
    assert!(
        parse_rollout_header(
            br#"{"type":"session_meta","payload":{"id":"thread-1","id":"thread-2"}}"#
        )
        .is_none()
    );

    let oversized_field = "x".repeat(MAX_FIELD_BYTES + 1);
    let header = parse_rollout_header(
        format!(
            "{}\n",
            json!({
                "type": "session_meta",
                "payload": {
                    "id": "thread-1",
                    "cwd": oversized_field,
                    "model_provider": oversized_field,
                    "agent_nickname": "bad\u{1b}",
                    "agent_role": "bad\u{202e}",
                    "agent_path": "safe-path",
                }
            })
        )
        .as_bytes(),
    )
    .unwrap();
    assert_eq!(header.session_id, "thread-1");
    assert!(header.workspace.is_none());
    assert!(header.model_provider.is_none());
    assert!(header.agent_nickname.is_none());
    assert!(header.agent_role.is_none());
    assert_eq!(header.agent_path.as_deref(), Some("safe-path"));
}

#[test]
fn absent_metadata_degrades_to_no_label_and_mismatched_state_never_relabels() {
    let home = Path::new("/authorized/codex");
    let path = "/authorized/codex/sessions/a.jsonl";
    let row_owner = owner("harness.codex.source-a", "absent");
    let header = parse_header(
        "absent",
        json!({
            "cwd": "/work/header",
            "model_provider": "provider",
            "agent_nickname": "Nick",
            "agent_role": "Role",
        }),
    );
    let row = ObservedCodexRow {
        owner: row_owner.clone(),
        rollout_path: Some(PathBuf::from(path)),
        header: Some(header),
        native_updated_at_unix_ns: Some(1_234),
    };
    let page = vec![row_owner.clone()];

    // Missing state and index at least degrade to no title; workspace and rich
    // header fields remain available and the roster row is not dropped.
    let state = BTreeMap::new();
    let projected = project(Some(home), &page, std::slice::from_ref(&row), &state, None);
    let metadata = &projected[&row_owner];
    assert!(metadata.title.is_none());
    assert!(metadata.title_source.is_none());
    assert_eq!(metadata.workspace.as_deref(), Some("/work/header"));
    assert_eq!(metadata.agent_name.as_deref(), Some("Nick"));
    assert_eq!(metadata.agent_role.as_deref(), Some("Role"));
    assert_eq!(metadata.model_provider.as_deref(), Some("provider"));
    assert_eq!(metadata.updated_at_unix_ns, Some(1_234));

    let index = parse_session_index(
        br#"{"id":"absent","thread_name":"Index title","updated_at":"1970-01-01T00:00:02Z"}
"#,
        &requested(&["absent"]),
    )
    .unwrap();
    let projected = project(
        Some(home),
        &page,
        std::slice::from_ref(&row),
        &state,
        Some(&index),
    );
    assert_eq!(projected[&row_owner].title.as_deref(), Some("Index title"));
    assert_eq!(projected[&row_owner].title_source, Some(TitleSource::Index));

    // With no header, state and index inputs, nothing is projected at all.
    let empty_row = ObservedCodexRow {
        owner: row_owner.clone(),
        rollout_path: None,
        header: None,
        native_updated_at_unix_ns: None,
    };
    assert!(project(Some(home), &page, &[empty_row], &state, None).is_empty());

    // State row bound to a different rollout path is ignored, and its presence
    // blocks borrowing the index title for this neighbour.
    let mut mismatched = metadata_state("/authorized/codex/sessions/different.jsonl");
    mismatched.name = Some("Neighbour title".into());
    mismatched.cwd = Some("/work/neighbour".into());
    mismatched.agent_nickname = Some("Neighbour".into());
    mismatched.updated_at_ms = Some(9_000);
    let state = BTreeMap::from([("absent".to_owned(), mismatched)]);
    let newer_index = parse_session_index(
        br#"{"id":"absent","thread_name":"Newer index","updated_at":"1970-01-01T00:00:09Z"}
"#,
        &requested(&["absent"]),
    )
    .unwrap();
    let projected = project(Some(home), &page, &[row], &state, Some(&newer_index));
    let metadata = &projected[&row_owner];
    assert!(metadata.title.is_none());
    assert_eq!(metadata.workspace.as_deref(), Some("/work/header"));
    assert_eq!(metadata.agent_name.as_deref(), Some("Nick"));
    assert_eq!(metadata.updated_at_unix_ns, Some(1_234));
}

#[test]
fn retained_missing_rollout_requires_home_source_identity_and_never_lets_index_override_state_title()
 {
    let home = Path::new("/authorized/codex");
    let normalized_path =
        normalize_rollout_path("/authorized/codex//sessions/./2026/retained.jsonl").unwrap();
    let source_id = rollout_source_id(&normalized_path).unwrap();
    assert_eq!(source_id.len(), "harness.codex.".len() + 32);
    let retained_owner = SessionOwner {
        source_id: source_id.clone(),
        session_id: "exact".into(),
        worker_id: Some("exact".into()),
    };
    let mut state_row = metadata_state("/authorized/codex//sessions/./2026/retained.jsonl");
    state_row.name = Some("Retained native task".into());
    state_row.cwd = Some("/work/retained".into());
    state_row.agent_nickname = Some("Faraday".into());
    state_row.agent_role = Some("Retained role".into());
    state_row.agent_path = Some("root/retained".into());
    state_row.model_provider = Some("local".into());
    state_row.updated_at_ms = Some(1_000);
    let state = BTreeMap::from([("exact".to_owned(), state_row)]);
    let index = parse_session_index(
        br#"{"id":"exact","thread_name":"Stale duplicate","updated_at":"2026-11-23T10:00:00Z"}
"#,
        &requested(&["exact"]),
    )
    .unwrap();
    let row = ObservedCodexRow {
        owner: retained_owner.clone(),
        rollout_path: None,
        header: None,
        native_updated_at_unix_ns: Some(777),
    };
    let projected = project(
        Some(home),
        std::slice::from_ref(&retained_owner),
        std::slice::from_ref(&row),
        &state,
        Some(&index),
    );
    let metadata = &projected[&retained_owner];
    assert_eq!(metadata.title.as_deref(), Some("Retained native task"));
    assert_eq!(metadata.title_source, Some(TitleSource::StateName));
    assert_eq!(metadata.workspace.as_deref(), Some("/work/retained"));
    assert_eq!(metadata.agent_name.as_deref(), Some("Faraday"));
    assert_eq!(metadata.agent_role.as_deref(), Some("Retained role"));
    assert_eq!(metadata.agent_path.as_deref(), Some("root/retained"));
    assert_eq!(metadata.model_provider.as_deref(), Some("local"));
    assert_eq!(metadata.updated_at_unix_ns, Some(1_000_000_000));
    assert!(projected.contains_key(&retained_owner));

    // A missing state title may use the index only when the session ID is
    // unique across the whole pinned page.
    let mut untitled_state = metadata_state("/authorized/codex/sessions/2026/retained.jsonl");
    untitled_state.cwd = Some("/work/retained".into());
    let untitled = BTreeMap::from([("exact".to_owned(), untitled_state)]);
    let index_title = parse_session_index(
        br#"{"id":"exact","thread_name":"Retained index rename","updated_at":"2026-11-23T10:00:00Z"}
"#,
        &requested(&["exact"]),
    )
    .unwrap();
    let projected = project(
        Some(home),
        std::slice::from_ref(&retained_owner),
        std::slice::from_ref(&row),
        &untitled,
        Some(&index_title),
    );
    assert_eq!(
        projected[&retained_owner].title.as_deref(),
        Some("Retained index rename")
    );
    assert_eq!(
        projected[&retained_owner].title_source,
        Some(TitleSource::Index)
    );

    let duplicate_owner = owner("other.source", "exact");
    let page = vec![retained_owner.clone(), duplicate_owner];
    let projected = project(
        Some(home),
        &page,
        std::slice::from_ref(&row),
        &untitled,
        Some(&index_title),
    );
    assert!(projected[&retained_owner].title.is_none());
    assert_eq!(
        projected[&retained_owner].workspace.as_deref(),
        Some("/work/retained")
    );

    // Foreign authorized home, wrong source ID, mismatched row path, unsafe
    // state path and missing rollout_path all fail closed.
    assert!(
        project(
            Some(Path::new("/other/home")),
            std::slice::from_ref(&retained_owner),
            std::slice::from_ref(&row),
            &state,
            Some(&index)
        )
        .is_empty()
    );
    let wrong_source = SessionOwner {
        source_id: "harness.codex.other".into(),
        ..retained_owner.clone()
    };
    assert!(
        project(
            Some(home),
            std::slice::from_ref(&wrong_source),
            &[ObservedCodexRow {
                owner: wrong_source.clone(),
                ..row.clone()
            }],
            &state,
            Some(&index)
        )
        .is_empty()
    );
    let mismatched_row = ObservedCodexRow {
        owner: retained_owner.clone(),
        rollout_path: Some(PathBuf::from(
            "/authorized/codex/sessions/2026/different.jsonl",
        )),
        ..row.clone()
    };
    assert!(
        project(
            Some(home),
            std::slice::from_ref(&retained_owner),
            &[mismatched_row],
            &state,
            Some(&index)
        )
        .is_empty()
    );
    let outside_home = BTreeMap::from([(
        "exact".to_owned(),
        metadata_state("/authorized/codex/other/retained.jsonl"),
    )]);
    assert!(
        project(
            Some(home),
            std::slice::from_ref(&retained_owner),
            std::slice::from_ref(&row),
            &outside_home,
            Some(&index)
        )
        .is_empty()
    );
    let unsafe_path = BTreeMap::from([(
        "exact".to_owned(),
        metadata_state("/authorized/codex/sessions/../retained.jsonl"),
    )]);
    assert!(
        project(
            Some(home),
            std::slice::from_ref(&retained_owner),
            std::slice::from_ref(&row),
            &unsafe_path,
            Some(&index)
        )
        .is_empty()
    );
    let missing_path = BTreeMap::from([(
        "exact".to_owned(),
        StateThreadMetadata {
            name: Some("No path".into()),
            ..Default::default()
        },
    )]);
    assert!(
        project(
            Some(home),
            std::slice::from_ref(&retained_owner),
            std::slice::from_ref(&row),
            &missing_path,
            Some(&index)
        )
        .is_empty()
    );
    assert!(
        project(
            None,
            std::slice::from_ref(&retained_owner),
            &[row],
            &state,
            Some(&index)
        )
        .is_empty()
    );

    // A known authorized path (raw rollout missing) still binds when it exactly
    // equals the normalized state path and source ID.
    let known_path_row = ObservedCodexRow {
        owner: retained_owner.clone(),
        rollout_path: Some(normalized_path),
        header: None,
        native_updated_at_unix_ns: None,
    };
    let projected = project(
        Some(home),
        std::slice::from_ref(&retained_owner),
        &[known_path_row],
        &state,
        None,
    );
    assert_eq!(
        projected[&retained_owner].title.as_deref(),
        Some("Retained native task")
    );
}

#[test]
fn duplicate_sources_with_one_thread_id_keep_separate_metadata_without_index_labels() {
    let home = Path::new("/authorized/codex");
    let path_a = "/authorized/codex/sessions/a.jsonl";
    let path_b = "/authorized/codex/sessions/b.jsonl";
    let owner_a = owner("harness.codex.a", "same");
    let owner_b = owner("harness.codex.b", "same");
    let header_a = parse_header("same", json!({"cwd": "/work/header-a"}));
    let header_b = parse_header("same", json!({"cwd": "/work/header-b"}));
    let mut state_b = metadata_state(path_b);
    state_b.cwd = Some("/work/state-b".into());
    state_b.agent_nickname = Some("Beta".into());
    state_b.updated_at_ms = Some(1_000);
    // One D-008 state row exists per thread ID and binds only its exact path.
    let state = BTreeMap::from([("same".to_owned(), state_b)]);
    let index = parse_session_index(
        br#"{"id":"same","thread_name":"Ambiguous title","updated_at":"2026-11-01T00:00:00Z"}
"#,
        &requested(&["same"]),
    )
    .unwrap();
    let rows = [
        ObservedCodexRow {
            owner: owner_a.clone(),
            rollout_path: Some(PathBuf::from(path_a)),
            header: Some(header_a),
            native_updated_at_unix_ns: None,
        },
        ObservedCodexRow {
            owner: owner_b.clone(),
            rollout_path: Some(PathBuf::from(path_b)),
            header: Some(header_b),
            native_updated_at_unix_ns: None,
        },
    ];
    let page = vec![owner_a.clone(), owner_b.clone()];
    let projected = project(Some(home), &page, &rows, &state, Some(&index));
    assert_eq!(projected.len(), 2);
    assert!(projected[&owner_a].title.is_none());
    assert!(projected[&owner_b].title.is_none());
    // Row b's exact state path applies only to b; a's header workspace remains.
    assert_eq!(projected[&owner_a].agent_name.as_deref(), None);
    assert_eq!(projected[&owner_b].agent_name.as_deref(), Some("Beta"));
    assert_eq!(
        projected[&owner_b].workspace.as_deref(),
        Some("/work/state-b")
    );
    assert_eq!(
        projected[&owner_a].workspace.as_deref(),
        Some("/work/header-a")
    );
}

#[test]
fn foreign_owner_and_worker_mismatches_never_project_labels() {
    let home = Path::new("/authorized/codex");
    let path = "/authorized/codex/sessions/exact.jsonl";
    let header = parse_header("exact", json!({"cwd": "/work/exact"}));
    let mut state_row = metadata_state(path);
    state_row.name = Some("Exact title".into());
    let state = BTreeMap::from([("exact".to_owned(), state_row)]);
    let index = parse_session_index(
        br#"{"id":"exact","thread_name":"Index title","updated_at":"1970-01-01T00:00:02Z"}
"#,
        &requested(&["exact"]),
    )
    .unwrap();

    let foreign = owner("harness.codex.source-a", "foreign");
    let row = ObservedCodexRow {
        owner: foreign.clone(),
        rollout_path: Some(PathBuf::from(path)),
        header: Some(header.clone()),
        native_updated_at_unix_ns: None,
    };
    let projected = project(
        Some(home),
        std::slice::from_ref(&foreign),
        std::slice::from_ref(&row),
        &state,
        Some(&index),
    );
    assert!(projected.is_empty());

    // A header with a child worker anchor matches only that exact worker path.
    let child_header = parse_rollout_header(
        br#"{"type":"session_meta","payload":{"id":"exact","session_id":"root","cwd":"/work/exact"}}"#,
    )
    .unwrap();
    let child_owner = SessionOwner {
        source_id: "harness.codex.source-a".into(),
        session_id: "exact".into(),
        worker_id: Some("exact".into()),
    };
    let child_row = ObservedCodexRow {
        owner: child_owner.clone(),
        rollout_path: Some(PathBuf::from(path)),
        header: Some(child_header.clone()),
        native_updated_at_unix_ns: None,
    };
    let projected = project(
        Some(home),
        std::slice::from_ref(&child_owner),
        std::slice::from_ref(&child_row),
        &state,
        None,
    );
    assert_eq!(
        projected[&child_owner].title.as_deref(),
        Some("Exact title")
    );
    assert_eq!(projected[&child_owner].agent_name, None);
    assert_eq!(projected.keys().collect::<Vec<_>>(), vec![&child_owner]);

    // Wrong worker anchor for the same header is rejected outright.
    let foreign_worker = SessionOwner {
        worker_id: Some("foreign-worker".into()),
        ..child_owner.clone()
    };
    let wrong_row = ObservedCodexRow {
        owner: foreign_worker.clone(),
        header: Some(child_header),
        ..child_row.clone()
    };
    let projected = project(
        Some(home),
        std::slice::from_ref(&foreign_worker),
        std::slice::from_ref(&wrong_row),
        &state,
        None,
    );
    assert!(!projected.contains_key(&foreign_worker));

    // A session-level owner may still bind a subagent rollout when the page has
    // no worker anchor, but the exact owner key is preserved.
    let session_level = owner("harness.codex.source-a", "exact");
    let session_row = ObservedCodexRow {
        owner: session_level.clone(),
        rollout_path: Some(PathBuf::from(path)),
        header: Some(
            parse_rollout_header(
                br#"{"type":"session_meta","payload":{"id":"exact","session_id":"root","cwd":"/work/exact"}}"#,
            )
            .unwrap(),
        ),
        native_updated_at_unix_ns: None,
    };
    let projected = project(
        Some(home),
        std::slice::from_ref(&session_level),
        std::slice::from_ref(&session_row),
        &state,
        None,
    );
    assert_eq!(
        projected[&session_level].title.as_deref(),
        Some("Exact title")
    );
}

#[test]
fn unsafe_control_text_and_graphemes_are_bounded_in_projection_and_paths() {
    let home = Path::new("/authorized/codex");
    let path = "/authorized/codex/sessions/unsafe.jsonl";
    let row_owner = owner("harness.codex.source-a", "unsafe");
    let header = parse_header("unsafe", json!({"cwd": "/work/../unsafe"}));
    let long_title = "界e\u{301}".repeat(70);
    let mut state_row = metadata_state(path);
    state_row.name = Some(long_title.clone());
    state_row.cwd = Some("/work/unsafe\u{202e}".into());
    state_row.agent_nickname = Some("bad\u{1b}[31m".into());
    state_row.agent_role = Some("bad\u{061c}role".into());
    state_row.model_provider = Some("safe-provider".into());
    state_row.updated_at_ms = Some(-1);
    let state = BTreeMap::from([("unsafe".to_owned(), state_row)]);
    let row = ObservedCodexRow {
        owner: row_owner.clone(),
        rollout_path: Some(PathBuf::from(path)),
        header: Some(header),
        native_updated_at_unix_ns: Some(5),
    };
    let page = vec![row_owner.clone()];
    let projected = project(Some(home), &page, &[row], &state, None);
    let metadata = &projected[&row_owner];
    let title = metadata.title.as_deref().unwrap();
    assert!(title.len() <= 256 && title.ends_with('…'));
    assert!(long_title.starts_with(title.trim_end_matches('…')));
    assert!(metadata.workspace.is_none());
    assert!(metadata.agent_name.is_none());
    assert!(metadata.agent_role.is_none());
    assert_eq!(metadata.model_provider.as_deref(), Some("safe-provider"));
    // Negative state clocks are omitted and the verified file clock remains.
    assert_eq!(metadata.updated_at_unix_ns, Some(5));

    // Paths reject relative, parent, control and oversized forms while
    // normalizing duplicate/dot separators without filesystem access.
    assert_eq!(
        normalize_rollout_path("/home//codex/./sessions/file.jsonl").unwrap(),
        PathBuf::from("/home/codex/sessions/file.jsonl")
    );
    assert!(normalize_rollout_path("relative/file.jsonl").is_none());
    assert!(normalize_rollout_path("/home/../etc/passwd").is_none());
    assert!(normalize_rollout_path("/home/unsafe\u{202e}/file.jsonl").is_none());
    assert!(normalize_rollout_path("/").is_none());
    assert!(normalize_rollout_path(&format!("/{}", "a".repeat(MAX_FIELD_BYTES + 1))).is_none());
    assert_eq!(
        rollout_source_id(Path::new("/home//codex/./sessions/file.jsonl")),
        rollout_source_id(Path::new("/home/codex/sessions/file.jsonl"))
    );
}
