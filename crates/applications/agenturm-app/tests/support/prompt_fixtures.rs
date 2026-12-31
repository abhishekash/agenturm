//! Prompt-only extensions to the synthetic P-003 fixture factory.
//!
//! The prompt qualification exercises assistant/tool rows that must never be
//! listed or revealed as user prompts, appends a later user write beyond the
//! committed cursor, and replaces or removes a configured source. All data is
//! bounded synthetic content under the factory's temporary root.

use crate::macos_fixtures::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

pub const PROVIDERS: [&str; 5] = ["codex", "claude", "pi", "opencode", "kiro"];

pub const CODEX_ASSISTANT_SENTINEL: &str = "CODEX_ASSISTANT_SENTINEL_6a1d";
pub const CODEX_TOOL_SENTINEL: &str = "CODEX_TOOL_SENTINEL_b2e4";
pub const CLAUDE_ASSISTANT_SENTINEL: &str = "CLAUDE_ASSISTANT_SENTINEL_7c3e";
pub const CLAUDE_TOOL_SENTINEL: &str = "CLAUDE_TOOL_SENTINEL_d4f5";
pub const PI_ASSISTANT_SENTINEL: &str = "PI_ASSISTANT_SENTINEL_8e5f";
pub const PI_TOOL_SENTINEL: &str = "PI_TOOL_SENTINEL_f6a7";
pub const OPENCODE_ASSISTANT_SENTINEL: &str = "OPENCODE_ASSISTANT_SENTINEL_9a7b";
pub const OPENCODE_TOOL_SENTINEL: &str = "OPENCODE_TOOL_SENTINEL_b8c9";
pub const KIRO_ASSISTANT_SENTINEL: &str = "KIRO_ASSISTANT_SENTINEL_a3d2";
pub const KIRO_TOOL_SENTINEL: &str = "KIRO_TOOL_SENTINEL_c5e4";

pub const LATER_PROMPT_FRAGMENT: &str = "later synthetic prompt after the committed cursor";

pub fn assistant_tool_sentinels(provider: &str) -> (&'static str, &'static str) {
    match provider {
        "codex" => (CODEX_ASSISTANT_SENTINEL, CODEX_TOOL_SENTINEL),
        "claude" => (CLAUDE_ASSISTANT_SENTINEL, CLAUDE_TOOL_SENTINEL),
        "pi" => (PI_ASSISTANT_SENTINEL, PI_TOOL_SENTINEL),
        "opencode" => (OPENCODE_ASSISTANT_SENTINEL, OPENCODE_TOOL_SENTINEL),
        "kiro" => (KIRO_ASSISTANT_SENTINEL, KIRO_TOOL_SENTINEL),
        other => panic!("unknown fixture provider {other}"),
    }
}

pub fn later_prompt(provider: &str) -> String {
    format!("{LATER_PROMPT_FRAGMENT} {provider} LATER_SENTINEL")
}

/// Add one assistant and one tool sentinel row to every P-003 provider source.
/// The rows use each provider's native shape but never become user prompts.
pub fn add_assistant_tool_sentinels(fixture: &FixtureRoot) {
    let line = |value: Value| format!("{value}\n");

    let codex = fixture.source_root("codex");
    let mut text = fs::read_to_string(&codex).expect("read codex fixture");
    text.push_str(&line(json!({
        "type": "event_msg",
        "timestamp": "2026-11-20T12:00:01.100Z",
        "payload": {
            "type": "item_completed",
            "thread_id": CODEX_SESSION,
            "turn_id": CODEX_TURN,
            "item": {
                "type": "AgentMessage",
                "id": "codex-assistant-sentinel",
                "phase": "final_answer",
                "text": CODEX_ASSISTANT_SENTINEL,
            },
        },
    })));
    text.push_str(&line(json!({
        "type": "event_msg",
        "timestamp": "2026-11-20T12:00:01.200Z",
        "payload": {
            "type": "item_completed",
            "thread_id": CODEX_SESSION,
            "turn_id": CODEX_TURN,
            "item": {
                "type": "CommandExecution",
                "id": "codex-tool-sentinel",
                "command": format!("echo {CODEX_TOOL_SENTINEL}"),
                "status": "completed",
                "exit_code": 0,
                "aggregated_output": CODEX_TOOL_SENTINEL,
                "cwd": "/synthetic/prompt-fixture",
                "environment": {},
            },
        },
    })));
    fs::write(&codex, text).expect("write codex prompt fixture");

    let claude = fixture.source_root("claude");
    let mut text = fs::read_to_string(&claude).expect("read claude fixture");
    text.push_str(&line(json!({
        "type": "assistant",
        "sessionId": CLAUDE_SESSION,
        "uuid": "claude-assistant-sentinel",
        "timestamp": "2026-11-20T12:00:01.100Z",
        "message": {
            "role": "assistant",
            "stop_reason": "tool_use",
            "content": [
                {"type": "text", "text": CLAUDE_ASSISTANT_SENTINEL},
                {
                    "type": "tool_use",
                    "id": "toolu_prompt_sentinel",
                    "name": "Bash",
                    "input": {"command": format!("echo {CLAUDE_TOOL_SENTINEL}")},
                },
            ],
        },
    })));
    text.push_str(&line(json!({
        "type": "user",
        "sessionId": CLAUDE_SESSION,
        "uuid": "claude-tool-result-sentinel",
        "timestamp": "2026-11-20T12:00:01.200Z",
        "message": {
            "role": "user",
            "content": [{
                "type": "tool_result",
                "tool_use_id": "toolu_prompt_sentinel",
                "content": CLAUDE_TOOL_SENTINEL,
            }],
        },
    })));
    fs::write(&claude, text).expect("write claude prompt fixture");

    let pi = fixture.source_root("pi");
    let mut text = fs::read_to_string(&pi).expect("read pi fixture");
    text.push_str(&line(json!({
        "type": "message",
        "id": "pi-assistant-sentinel",
        "timestamp": "2026-11-20T12:00:01.100Z",
        "message": {
            "role": "assistant",
            "stopReason": "toolUse",
            "content": [
                {"type": "text", "text": PI_ASSISTANT_SENTINEL},
                {
                    "type": "toolCall",
                    "id": "pi-tool-sentinel",
                    "name": "read",
                    "arguments": {"path": format!("/synthetic/{PI_TOOL_SENTINEL}")},
                },
            ],
        },
    })));
    text.push_str(&line(json!({
        "type": "message",
        "id": "pi-tool-result-sentinel",
        "timestamp": "2026-11-20T12:00:01.200Z",
        "message": {
            "role": "toolResult",
            "toolCallId": "pi-tool-sentinel",
            "toolName": "read",
            "isError": false,
            "content": PI_TOOL_SENTINEL,
        },
    })));
    fs::write(&pi, text).expect("write pi prompt fixture");

    let opencode = fixture.source_root("opencode");
    let db = rusqlite::Connection::open(&opencode).expect("open opencode prompt fixture");
    db.execute(
        "UPDATE session_message SET data=?1 WHERE id='msg_asst' AND session_id=?2",
        rusqlite::params![
            json!({
                "text": OPENCODE_ASSISTANT_SENTINEL,
                "content": [{"type": "text", "text": OPENCODE_ASSISTANT_SENTINEL}],
            })
            .to_string(),
            OPENCODE_SESSION
        ],
    )
    .expect("write opencode assistant sentinel");
    let existing_part: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM session_part WHERE session_id=?1 AND type='tool'",
            [OPENCODE_SESSION],
            |row| row.get(0),
        )
        .expect("count opencode tool parts");
    assert_eq!(existing_part, 0);
    db.execute(
        "INSERT INTO session_part(message_id, session_id, ordinal, type, call_id, \
         time_created, time_updated, data) VALUES \
         ('msg_asst', ?1, 1, 'tool', 'call_opencode_sentinel', 1, 1, ?2)",
        rusqlite::params![
            OPENCODE_SESSION,
            json!({
                "name": "shell",
                "state": {
                    "status": "completed",
                    "input": {"command": format!("echo {OPENCODE_TOOL_SENTINEL}")},
                    "metadata": {"status": "completed", "exit": 0},
                    "content": [{"type": "text", "text": OPENCODE_TOOL_SENTINEL}],
                },
            })
            .to_string()
        ],
    )
    .expect("write opencode tool sentinel");
    drop(db);

    let kiro = fixture.source_root("kiro");
    let mut text = fs::read_to_string(&kiro).expect("read kiro fixture");
    text.push_str(&line(json!({
        "id": "kiro-assistant-sentinel",
        "timestamp": "2026-11-20T12:00:01.100Z",
        "payload": {
            "type": "assistant",
            "operationType": "Say",
            "content": KIRO_ASSISTANT_SENTINEL,
        },
    })));
    text.push_str(&line(json!({
        "id": "kiro-tool-call-sentinel",
        "timestamp": "2026-11-20T12:00:01.200Z",
        "payload": {
            "type": "tool_call",
            "toolCallId": "call_kiro_sentinel",
            "toolName": "run_command",
            "args": {"command": format!("echo {KIRO_TOOL_SENTINEL}")},
        },
    })));
    text.push_str(&line(json!({
        "id": "kiro-tool-result-sentinel",
        "timestamp": "2026-11-20T12:00:01.300Z",
        "payload": {
            "type": "tool_result",
            "toolCallId": "call_kiro_sentinel",
            "success": true,
            "content": KIRO_TOOL_SENTINEL,
        },
    })));
    fs::write(&kiro, text).expect("write kiro prompt fixture");
}

/// Replace the Pi fixture source with many ordered synthetic user prompts in
/// one session. Reusable by timing fixtures that need a large prompt window.
pub fn write_many_prompts(fixture: &FixtureRoot, count: usize) {
    let path = fixture.source_root("pi");
    let mut text = String::new();
    text.push_str(&format!(
        "{}\n",
        json!({
            "type": "session", "id": PI_SESSION, "timestamp": "2026-11-20T12:00:00Z",
            "cwd": fixture.workspace().to_string_lossy(),
        })
    ));
    text.push_str(&format!(
        "{}\n",
        json!({"type": "session_info", "sessionId": PI_SESSION, "name": PI_TITLE})
    ));
    for index in 0..count {
        let timestamp = format!("2026-11-20T12:{:02}:{:02}Z", index / 60, index % 60);
        text.push_str(&format!(
            "{}\n",
            json!({
                "type": "message",
                "id": format!("timing-prompt-{index:03}"),
                "timestamp": timestamp,
                "message": {
                    "role": "user",
                    "content": format!(
                        "synthetic timing prompt {index:03} TIMING_PROMPT_{index:03} with enough prose to exercise wrapping in the reader"
                    ),
                },
            })
        ));
    }
    fs::write(&path, text).expect("write many-prompt pi source");
}

/// Seed unrelated assistant observations into an existing synthetic database
/// so prompt reads are tested against a large archive. Reusable by timing
/// fixtures; prints no observation bodies.
pub fn seed_unrelated_events(db: &Path, count: usize) {
    use agenturm_kernel::{
        ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationStore,
    };
    use agenturm_store::Store;
    let mut store = Store::open(db).expect("open timing store");
    let source = ExtensionId::parse("harness.timing-noise").unwrap();
    let mut previous: Option<String> = None;
    let mut batch = 0usize;
    while batch * 2_000 < count {
        let start = batch * 2_000;
        let end = (start + 2_000).min(count);
        let observations = (start..end)
            .map(|index| Observation {
                harness_id: source.clone(),
                event_id: format!("timing-noise-{index:06}"),
                revision: 0,
                identity: ObservationIdentity::session("timing-noise-session"),
                observed_at_unix_ns: u64::try_from(index).unwrap() + 1,
                kind: ObservationKind::Message {
                    role: "assistant".into(),
                },
            })
            .collect::<Vec<_>>();
        let next = format!("timing-noise-cursor-{batch}");
        ObservationStore::commit(
            &mut store,
            source.as_str(),
            previous.as_deref(),
            &next,
            &observations,
        )
        .expect("commit timing noise");
        previous = Some(next);
        batch += 1;
    }
}

pub fn built_pi_binaries() -> Option<RuntimeBinaries> {
    if let Some(binaries) = runtime_binaries() {
        return Some(binaries);
    }
    let dir = PathBuf::from(env!("CARGO_BIN_EXE_agenturm"))
        .parent()?
        .to_path_buf();
    let host = dir.join("agenturm-plugin-host");
    let adapter = dir.join("agenturm-pi-harness");
    if !host.is_file() || !adapter.is_file() {
        return None;
    }
    let mut adapters = BTreeMap::new();
    adapters.insert("pi", adapter);
    Some(RuntimeBinaries {
        plugin_host: host,
        adapters,
    })
}

/// Append one new native user row after the committed cursor. The caller
/// collects again to admit it into history.
pub fn append_later_user_prompt(fixture: &FixtureRoot, provider: &str, text: &str) {
    let line = |value: Value| format!("{value}\n");
    match provider {
        "codex" => {
            let path = fixture.source_root("codex");
            let mut body = fs::read_to_string(&path).expect("read codex fixture");
            body.push_str(&line(json!({
                "type": "event_msg",
                "timestamp": "2026-11-20T12:00:09Z",
                "payload": {"type": "task_started", "turn_id": "codex-turn-later"},
            })));
            body.push_str(&line(json!({
                "type": "event_msg",
                "timestamp": "2026-11-20T12:00:09.500Z",
                "payload": {
                    "type": "item_completed",
                    "thread_id": CODEX_SESSION,
                    "turn_id": "codex-turn-later",
                    "item": {
                        "type": "UserMessage",
                        "content": [{"type": "text", "text": text}],
                    },
                },
            })));
            body.push_str(&line(json!({
                "type": "event_msg",
                "timestamp": "2026-11-20T12:00:10Z",
                "payload": {"type": "task_complete", "turn_id": "codex-turn-later"},
            })));
            fs::write(&path, body).expect("write codex later prompt");
        }
        "claude" => {
            let path = fixture.source_root("claude");
            let mut body = fs::read_to_string(&path).expect("read claude fixture");
            body.push_str(&line(json!({
                "type": "user",
                "sessionId": CLAUDE_SESSION,
                "uuid": "claude-later-user",
                "timestamp": "2026-11-20T12:00:09Z",
                "message": {"role": "user", "content": text},
            })));
            fs::write(&path, body).expect("write claude later prompt");
        }
        "pi" => {
            let path = fixture.source_root("pi");
            let mut body = fs::read_to_string(&path).expect("read pi fixture");
            body.push_str(&line(json!({
                "type": "message",
                "id": "pi-later-user",
                "timestamp": "2026-11-20T12:00:09Z",
                "message": {"role": "user", "content": text},
            })));
            fs::write(&path, body).expect("write pi later prompt");
        }
        "opencode" => {
            let path = fixture.source_root("opencode");
            let db = rusqlite::Connection::open(&path).expect("open opencode fixture");
            let seq: i64 = db
                .query_row(
                    "SELECT COALESCE(MAX(seq),0)+1 FROM session_message WHERE session_id=?1",
                    [OPENCODE_SESSION],
                    |row| row.get(0),
                )
                .expect("next opencode sequence");
            let updated = i64::try_from(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("clock after epoch")
                    .as_millis(),
            )
            .expect("time fits i64")
                + 5_000;
            db.execute(
                "INSERT INTO session_message(id, session_id, type, seq, time_created, \
                 time_updated, data) VALUES ('msg_later_user', ?1, 'user', ?2, ?3, ?3, ?4)",
                rusqlite::params![
                    OPENCODE_SESSION,
                    seq,
                    updated,
                    json!({"text": text}).to_string()
                ],
            )
            .expect("insert opencode later user");
            db.execute(
                "UPDATE session_v2 SET time_updated=?1 WHERE id=?2",
                rusqlite::params![updated, OPENCODE_SESSION],
            )
            .expect("advance opencode session");
        }
        "kiro" => {
            let path = fixture.source_root("kiro");
            let mut body = fs::read_to_string(&path).expect("read kiro fixture");
            body.push_str(&line(json!({
                "id": "kiro-turn-end-before-later",
                "timestamp": "2026-11-20T12:00:08Z",
                "payload": {"type": "turn_end", "stopReason": "end_turn"},
            })));
            body.push_str(&line(json!({
                "id": "kiro-later-user",
                "timestamp": "2026-11-20T12:00:09Z",
                "payload": {"type": "user", "content": text},
            })));
            fs::write(&path, body).expect("write kiro later prompt");
        }
        other => panic!("unknown fixture provider {other}"),
    }
}

/// Replace the configured source with a new file/database inode while keeping
/// valid synthetic content, so only the committed source identity differs.
pub fn replace_source(fixture: &FixtureRoot, provider: &str) {
    let path = fixture.source_root(provider);
    if provider == "opencode" {
        let replacement = path.with_file_name("opencode-replacement.db");
        let _ = fs::remove_file(&replacement);
        let db = rusqlite::Connection::open(&path).expect("open opencode fixture");
        db.execute(
            "VACUUM INTO ?1",
            [replacement.to_str().expect("UTF-8 replacement path")],
        )
        .expect("snapshot opencode database");
        drop(db);
        for suffix in ["-wal", "-shm", "-journal"] {
            let _ = fs::remove_file(format!("{}{suffix}", path.display()));
        }
        fs::rename(&replacement, &path).expect("replace opencode database");
    } else {
        let replacement = path.with_file_name(format!("{}-replacement.jsonl", provider));
        fs::copy(&path, &replacement).expect("copy source replacement");
        fs::rename(&replacement, &path).expect("replace source");
    }
}

pub fn remove_source(fixture: &FixtureRoot, provider: &str) {
    let path = fixture.source_root(provider);
    fs::remove_file(&path).expect("remove configured source");
    if provider == "opencode" {
        for suffix in ["-wal", "-shm", "-journal"] {
            let _ = fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }
}

pub struct RuntimeBinaries {
    pub plugin_host: PathBuf,
    pub adapters: BTreeMap<&'static str, PathBuf>,
}

/// Resolve the real configured adapter and plugin-host binaries from CI/local
/// environment. Returns `None` when no runtime paths are configured so the
/// default read-only test command can skip cleanly.
pub fn runtime_binaries() -> Option<RuntimeBinaries> {
    let host = std::env::var_os("AGENTURM_RUNTIME_PLUGIN_HOST")?;
    if host.is_empty() {
        return None;
    }
    let mut adapters = BTreeMap::new();
    for provider in PROVIDERS {
        let key = format!("AGENTURM_RUNTIME_{}_ADAPTER", provider.to_ascii_uppercase());
        let value: OsString = std::env::var_os(&key)?;
        if value.is_empty() {
            return None;
        }
        adapters.insert(provider, PathBuf::from(value));
    }
    Some(RuntimeBinaries {
        plugin_host: PathBuf::from(host),
        adapters,
    })
}

pub fn runtime_adapter(provider: &str) -> Option<(PathBuf, PathBuf)> {
    let host = std::env::var_os("AGENTURM_RUNTIME_PLUGIN_HOST")?;
    let key = format!("AGENTURM_RUNTIME_{}_ADAPTER", provider.to_ascii_uppercase());
    let adapter = std::env::var_os(key)?;
    Some((PathBuf::from(host), PathBuf::from(adapter)))
}

/// Pin the plugin host and all five adapters under the fixture root and write
/// one regular version-2 collection config with all five P-003 sources.
pub fn write_all_provider_collection(
    fixture: &FixtureRoot,
    binaries: &RuntimeBinaries,
) -> (PathBuf, PathBuf) {
    assert!(
        binaries.plugin_host.is_absolute() && binaries.plugin_host.is_file(),
        "plugin host must be an absolute file"
    );
    let dir = fixture.root().join("prompt-state");
    fs::create_dir_all(&dir).expect("create prompt collection state");
    let pinned_host = dir.join("agenturm-plugin-host");
    fs::copy(&binaries.plugin_host, &pinned_host).expect("pin plugin host");
    let mut plugins = Vec::new();
    let mut sources = Vec::new();
    for entry in fixture.providers() {
        let adapter = binaries
            .adapters
            .get(entry.provider)
            .unwrap_or_else(|| panic!("missing adapter for {}", entry.provider));
        assert!(
            adapter.is_absolute() && adapter.is_file(),
            "adapter {} must be an absolute file",
            adapter.display()
        );
        let pinned = dir.join(format!("{}-adapter", entry.provider));
        fs::copy(adapter, &pinned).expect("pin fixture adapter");
        let sha256 = format!(
            "{:x}",
            Sha256::digest(fs::read(&pinned).expect("read pinned adapter"))
        );
        plugins.push(json!({
            "plugin_id": entry.plugin_id,
            "adapter": pinned,
            "sha256": sha256,
            "protocol": 1,
            "features": ["source-adapter/1", "configured-root/1"],
            "observation_format": "agenturm-observations/1",
        }));
        sources.push(json!({
            "plugin_id": entry.plugin_id,
            "source_id": entry.source_id,
            "source_root": fixture.source_root(entry.provider),
        }));
    }
    let catalog = dir.join("catalog.json");
    fs::write(
        &catalog,
        serde_json::to_vec(&json!({"version": 1, "plugins": plugins}))
            .expect("encode fixture catalog"),
    )
    .expect("write fixture catalog");
    let config = dir.join("sources.json");
    fs::write(
        &config,
        serde_json::to_vec(&json!({
            "version": 2,
            "plugin_host": pinned_host,
            "plugin_catalog": catalog,
            "sources": sources,
        }))
        .expect("encode fixture config"),
    )
    .expect("write fixture config");
    (config, fixture.history_db())
}

/// Pin one provider's plugin host and adapter for a prompt-only fixture.
pub fn write_provider_collection(
    fixture: &FixtureRoot,
    provider: &str,
    binaries: &RuntimeBinaries,
) -> (PathBuf, PathBuf) {
    let entry = fixture.provider(provider);
    let dir = fixture.root().join("prompt-state").join(provider);
    fs::create_dir_all(&dir).expect("create prompt provider state");
    let pinned_host = dir.join("agenturm-plugin-host");
    fs::copy(&binaries.plugin_host, &pinned_host).expect("pin plugin host");
    let adapter = binaries
        .adapters
        .get(provider)
        .unwrap_or_else(|| panic!("missing adapter for {provider}"));
    let pinned = dir.join("adapter");
    fs::copy(adapter, &pinned).expect("pin fixture adapter");
    let sha256 = format!(
        "{:x}",
        Sha256::digest(fs::read(&pinned).expect("read pinned adapter"))
    );
    let catalog = dir.join("catalog.json");
    fs::write(
        &catalog,
        serde_json::to_vec(&json!({
            "version": 1,
            "plugins": [{
                "plugin_id": entry.plugin_id,
                "adapter": pinned,
                "sha256": sha256,
                "protocol": 1,
                "features": ["source-adapter/1", "configured-root/1"],
                "observation_format": "agenturm-observations/1",
            }],
        }))
        .expect("encode fixture catalog"),
    )
    .expect("write fixture catalog");
    let config = dir.join("sources.json");
    fs::write(
        &config,
        serde_json::to_vec(&json!({
            "version": 2,
            "plugin_host": pinned_host,
            "plugin_catalog": catalog,
            "sources": [{
                "plugin_id": entry.plugin_id,
                "source_id": entry.source_id,
                "source_root": fixture.source_root(provider),
            }],
        }))
        .expect("encode fixture config"),
    )
    .expect("write fixture config");
    (config, fixture.history_db())
}

pub fn source_contains_noise(fixture: &FixtureRoot, provider: &str) -> bool {
    let (assistant, tool) = assistant_tool_sentinels(provider);
    if provider == "opencode" {
        let path = fixture.source_root(provider);
        let db = rusqlite::Connection::open(&path).expect("open opencode fixture");
        let message: String = db
            .query_row(
                "SELECT data FROM session_message WHERE id='msg_asst' AND session_id=?1",
                [OPENCODE_SESSION],
                |row| row.get(0),
            )
            .expect("read opencode assistant sentinel");
        let part: String = db
            .query_row(
                "SELECT data FROM session_part WHERE session_id=?1 AND type='tool'",
                [OPENCODE_SESSION],
                |row| row.get(0),
            )
            .expect("read opencode tool sentinel");
        message.contains(assistant) && part.contains(tool)
    } else {
        let text = fs::read_to_string(fixture.source_root(provider)).expect("read fixture source");
        text.contains(assistant) && text.contains(tool)
    }
}

pub fn source_path(fixture: &FixtureRoot, provider: &str) -> PathBuf {
    fixture.source_root(provider)
}

pub fn path_exists(path: &Path) -> bool {
    path.exists()
}
