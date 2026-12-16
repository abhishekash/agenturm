//! Deterministic synthetic macOS source fixtures for prompts, labels and
//! projects (P-003). Builds a repeatable temporary HOME containing Codex,
//! Claude Code, Pi, OpenCode (SQLite/WAL) and Kiro sources with fixed IDs,
//! revisions and times. SQLite databases are generated at runtime; nothing
//! here reads a real home directory. Golden expectations live in
//! `crates/test-support/fixtures/macos/expected.json`.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const WORKSPACE_SUFFIX: &str = "workspaces/draft review – ünïcode";
pub const DUPLICATE_SESSION_ID: &str = "shared-session-003";
pub const SYNTHETIC_PLUGIN_ID: &str = "fixture.macos-synthetic-003";

pub const CODEX_PLUGIN_ID: &str = "example.rust-codex-harness";
pub const CLAUDE_PLUGIN_ID: &str = "example.rust-claude-harness";
pub const PI_PLUGIN_ID: &str = "example.rust-pi-harness";
pub const OPENCODE_PLUGIN_ID: &str = "example.rust-opencode-harness";
pub const KIRO_PLUGIN_ID: &str = "example.rust-kiro-harness";

pub const CODEX_SESSION: &str = DUPLICATE_SESSION_ID;
pub const CLAUDE_SESSION: &str = DUPLICATE_SESSION_ID;
pub const PI_SESSION: &str = "pi-session-003";
pub const PI_UNNAMED_SESSION: &str = "pi-unnamed-003";
pub const OPENCODE_SESSION: &str = "ses_003p003";
pub const OPENCODE_UNNAMED_SESSION: &str = "ses_unnamed_003";
pub const KIRO_SESSION: &str = "sess_003p003";
pub const KIRO_WORKER: &str = "worker-003";

pub const CODEX_TURN: &str = "codex-turn-001";
pub const CLAUDE_TURN: &str = "claude-turn-001";
pub const PI_TURN: &str = "pi-turn-001";
pub const KIRO_TURN: &str = "kiro-turn-001";

pub const CODEX_TITLE: &str = "Codex explicit title";
pub const CLAUDE_TITLE: &str = "Claude explicit title";
pub const PI_TITLE: &str = "Pi explicit title";
pub const OPENCODE_TITLE: &str = "OpenCode explicit title";

pub const CODEX_PROMPT: &str = "review the synthetic Codex handoff CODEX_SENTINEL_7f3a";
pub const CLAUDE_PROMPT: &str = "review the synthetic Claude handoff CLAUDE_SENTINEL_91bc";
pub const PI_PROMPT: &str = "review the synthetic Pi handoff PI_SENTINEL_55d0";
pub const OPENCODE_PROMPT: &str = "review the synthetic OpenCode handoff OPENCODE_SENTINEL_2e77";
pub const KIRO_PROMPT: &str = "review the synthetic Kiro handoff KIRO_SENTINEL_8c41";

pub const CODEX_SENTINEL: &str = "CODEX_SENTINEL_7f3a";
pub const CLAUDE_SENTINEL: &str = "CLAUDE_SENTINEL_91bc";
pub const PI_SENTINEL: &str = "PI_SENTINEL_55d0";
pub const OPENCODE_SENTINEL: &str = "OPENCODE_SENTINEL_2e77";
pub const KIRO_SENTINEL: &str = "KIRO_SENTINEL_8c41";

const BASE_TS: &str = "2026-11-20T12:00:00Z";
const BASE_MS: i64 = 1_795_176_000_000;

static COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderFixture {
    pub provider: &'static str,
    pub plugin_id: &'static str,
    pub source_id: &'static str,
    pub session_id: &'static str,
    pub title: Option<&'static str>,
    pub prompt: &'static str,
    pub sentinel: &'static str,
    /// Path relative to the fixture root (forward slashes).
    pub source_relative: &'static str,
}

/// A generated fixture root. Removing it on drop deletes only this root.
/// The OpenCode WAL writer stays open for the root's lifetime so the live
/// `-wal`/`-shm` sidecars exist, mirroring a running OpenCode database.
pub struct FixtureRoot {
    root: PathBuf,
    opencode_writer: Option<rusqlite::Connection>,
    /// Build-time millisecond base for OpenCode rows. The OpenCode reader
    /// only polls sessions updated within 48h of now, so these times are
    /// fixed offsets from the build instant (like the harness fixture).
    opencode_base_ms: i64,
}

impl FixtureRoot {
    pub fn build() -> Self {
        Self::build_in(unique_root())
    }

    /// Build into `root`, which must not exist yet and is removed on drop.
    pub fn build_in(root: PathBuf) -> Self {
        assert!(
            !root.exists(),
            "fixture root {} must not already exist",
            root.display()
        );
        // The system temp directory on macOS reaches the real temp volume via
        // the /var alias. Resolve this trusted synthetic root once after
        // creating it; production source opens keep refusing symlink aliases.
        fs::create_dir_all(&root).expect("create fixture root");
        let root = root.canonicalize().expect("canonicalize fixture root");
        let mut fixture = Self {
            root,
            opencode_writer: None,
            opencode_base_ms: 0,
        };
        fixture.populate();
        fixture
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    pub fn workspace(&self) -> PathBuf {
        self.root.join(WORKSPACE_SUFFIX)
    }

    pub fn history_db(&self) -> PathBuf {
        self.root.join("history.sqlite")
    }

    pub fn providers(&self) -> Vec<ProviderFixture> {
        vec![
            ProviderFixture {
                provider: "codex",
                plugin_id: CODEX_PLUGIN_ID,
                source_id: "harness.codex",
                session_id: CODEX_SESSION,
                title: Some(CODEX_TITLE),
                prompt: CODEX_PROMPT,
                sentinel: CODEX_SENTINEL,
                source_relative: "home/.codex/sessions/2026/11/20/rollout-2026-11-20T12-00-00-shared-session-003.jsonl",
            },
            ProviderFixture {
                provider: "claude",
                plugin_id: CLAUDE_PLUGIN_ID,
                source_id: "harness.claude",
                session_id: CLAUDE_SESSION,
                title: Some(CLAUDE_TITLE),
                prompt: CLAUDE_PROMPT,
                sentinel: CLAUDE_SENTINEL,
                source_relative: "home/.claude/projects/workspaces-draft-review/11111111-2222-3333-4444-555555555555.jsonl",
            },
            ProviderFixture {
                provider: "pi",
                plugin_id: PI_PLUGIN_ID,
                source_id: "harness.pi",
                session_id: PI_SESSION,
                title: Some(PI_TITLE),
                prompt: PI_PROMPT,
                sentinel: PI_SENTINEL,
                source_relative: "home/.pi/agent/sessions/draft-review/2026-11-20T12-00-00_pi-session-003.jsonl",
            },
            ProviderFixture {
                provider: "opencode",
                plugin_id: OPENCODE_PLUGIN_ID,
                source_id: "harness.opencode",
                session_id: OPENCODE_SESSION,
                title: Some(OPENCODE_TITLE),
                prompt: OPENCODE_PROMPT,
                sentinel: OPENCODE_SENTINEL,
                source_relative: "home/Library/Application Support/opencode/opencode.db",
            },
            ProviderFixture {
                provider: "kiro",
                plugin_id: KIRO_PLUGIN_ID,
                source_id: "harness.kiro",
                session_id: KIRO_SESSION,
                title: None,
                prompt: KIRO_PROMPT,
                sentinel: KIRO_SENTINEL,
                source_relative: "home/.kiro/sessions/sess_003p003/messages.jsonl",
            },
        ]
    }

    pub fn provider(&self, provider: &str) -> ProviderFixture {
        self.providers()
            .into_iter()
            .find(|entry| entry.provider == provider)
            .unwrap_or_else(|| panic!("unknown fixture provider {provider}"))
    }

    pub fn source_root(&self, provider: &str) -> PathBuf {
        self.root.join(self.provider(provider).source_relative)
    }

    pub fn kiro_worker_root(&self) -> PathBuf {
        self.home().join(format!(
            ".kiro/sessions/sess_003p003/sub-executions/{KIRO_WORKER}.jsonl"
        ))
    }

    pub fn pi_unnamed_root(&self) -> PathBuf {
        self.home()
            .join(".pi/agent/sessions/draft-review/2026-11-20T12-00-00_pi-unnamed-003.jsonl")
    }

    /// Relative path -> bytes for every non-SQLite file (determinism checks).
    pub fn text_snapshot(&self) -> BTreeMap<String, Vec<u8>> {
        let mut files = BTreeMap::new();
        let mut stack = vec![self.root.clone()];
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir).expect("read fixture directory") {
                let entry = entry.expect("read fixture entry");
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                if name.ends_with(".sqlite")
                    || name.ends_with(".db")
                    || name.ends_with("-wal")
                    || name.ends_with("-shm")
                    || name.ends_with("-journal")
                {
                    continue;
                }
                let relative = path
                    .strip_prefix(&self.root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                let bytes = fs::read(&path).expect("read fixture file");
                // Absolute root paths differ between roots; normalize them so
                // snapshots compare the generated content, not the location.
                let bytes = match String::from_utf8(bytes) {
                    Ok(text) => text
                        .replace(&*self.root.to_string_lossy(), "<fixture-root>")
                        .into_bytes(),
                    Err(error) => error.into_bytes(),
                };
                files.insert(relative, bytes);
            }
        }
        files
    }

    /// Logical rows of a generated SQLite database (never raw bytes).
    pub fn sqlite_dump(&self, provider: &str) -> Vec<String> {
        let db_path = match provider {
            "codex" => self.codex_state_db(),
            "opencode" => self.source_root("opencode"),
            other => panic!("no SQLite dump for {other}"),
        };
        let rows = |sql: &str| -> Vec<String> {
            let db = rusqlite::Connection::open(&db_path).expect("open fixture database");
            let mut stmt = db.prepare(sql).expect("prepare fixture dump");
            let count = stmt.column_count();
            let mapped = stmt
                .query_map([], |row| {
                    let mut fields = Vec::new();
                    for index in 0..count {
                        fields.push(row.get::<_, Option<rusqlite::types::Value>>(index)?);
                    }
                    Ok(fields)
                })
                .expect("query fixture dump");
            mapped
                .map(|row| {
                    row.expect("fixture dump row")
                        .iter()
                        .map(|value| match value {
                            None => "NULL".to_owned(),
                            Some(rusqlite::types::Value::Null) => "NULL".to_owned(),
                            Some(rusqlite::types::Value::Integer(v)) => v.to_string(),
                            Some(rusqlite::types::Value::Text(v)) => v.clone(),
                            Some(other) => format!("{other:?}"),
                        })
                        .collect::<Vec<_>>()
                        .join("|")
                        .replace(&*self.root.to_string_lossy(), "<fixture-root>")
                })
                .collect()
        };
        let dump = match provider {
            "codex" => rows(
                "SELECT id, rollout_path, name, title, cwd, model_provider, updated_at_ms \
                 FROM threads ORDER BY id",
            ),
            "opencode" => {
                let mut out = rows(
                    "SELECT id, title, directory, time_created, time_updated \
                     FROM session_v2 ORDER BY id",
                );
                out.extend(rows(
                    "SELECT id, session_id, type, seq, time_updated, data \
                     FROM session_message ORDER BY session_id, seq",
                ));
                out
            }
            other => panic!("no SQLite dump for {other}"),
        };
        self.normalize_dump(dump)
    }

    fn normalize_dump(&self, rows: Vec<String>) -> Vec<String> {
        rows.into_iter()
            .map(|row| {
                let mut normalized = row;
                for offset in [0, -118_000, -118_500, -119_000, -120_000] {
                    normalized = normalized.replace(
                        &((self.opencode_base_ms + offset).to_string()),
                        &format!("<now{offset}>"),
                    );
                }
                normalized
            })
            .collect()
    }

    fn codex_state_db(&self) -> PathBuf {
        self.home().join(".codex/state_5.sqlite")
    }

    fn clone_root(&self) -> Self {
        let target = unique_root();
        fs::create_dir_all(&target).expect("create fixture clone root");
        let target = target
            .canonicalize()
            .expect("canonicalize fixture clone root");
        copy_tree(&self.root, &target);
        let mut cloned = Self {
            root: target,
            opencode_writer: None,
            opencode_base_ms: self.opencode_base_ms,
        };
        cloned.opencode_writer = Some(cloned.open_opencode_writer());
        cloned
    }

    fn open_opencode_writer(&self) -> rusqlite::Connection {
        let db = rusqlite::Connection::open(self.source_root("opencode"))
            .expect("open cloned opencode WAL writer");
        db.pragma_update(None, "wal_autocheckpoint", 0)
            .expect("disable autocheckpoint on cloned opencode writer");
        db
    }

    pub fn variant_missing_source(&self) -> Self {
        let fixture = self.clone_root();
        fs::remove_file(fixture.source_root("claude")).expect("remove claude source");
        fixture
    }

    pub fn variant_wrong_worker(&self) -> Self {
        let fixture = self.clone_root();
        let path = fixture.source_root("pi");
        let text = fs::read_to_string(&path).expect("read pi source");
        let mut rewritten = String::new();
        let mut applied = false;
        for existing in text.lines() {
            let mut row: Value = serde_json::from_str(existing).expect("parse pi row");
            if row.get("type").and_then(Value::as_str) == Some("session_info") {
                row["agentId"] = json!("wrong-worker-003");
                applied = true;
            }
            rewritten.push_str(&row.to_string());
            rewritten.push('\n');
        }
        assert!(applied, "wrong-worker rewrite must apply");
        fs::write(&path, rewritten).expect("write wrong-worker pi source");
        fixture
    }

    pub fn variant_tail_beyond_cursor(&self) -> Self {
        let fixture = self.clone_root();
        let path = fixture.source_root("pi");
        let len = fs::metadata(&path).expect("pi source metadata").len();
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .expect("open pi source for truncation")
            .set_len(len / 2)
            .expect("truncate pi source");
        fixture
    }

    pub fn variant_replaced_db(&self) -> Self {
        let mut fixture = self.clone_root();
        fixture.opencode_writer = None;
        let path = fixture.source_root("opencode");
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let candidate = PathBuf::from(format!("{}{suffix}", path.display()));
            let _ = fs::remove_file(candidate);
        }
        let workspace = fixture.workspace();
        let (writer, base_ms) = create_opencode_db(&path, &workspace, "Replaced database title");
        fixture.opencode_writer = Some(writer);
        fixture.opencode_base_ms = base_ms;
        fixture
    }

    #[cfg(unix)]
    pub fn variant_symlink_source(&self) -> Self {
        let fixture = self.clone_root();
        let path = fixture.source_root("pi");
        let real = PathBuf::from(format!("{}.real", path.display()));
        fs::rename(&path, &real).expect("rename pi source aside");
        std::os::unix::fs::symlink(&real, &path).expect("symlink pi source");
        fixture
    }

    pub fn variant_invalid_utf8(&self) -> Self {
        let fixture = self.clone_root();
        let path = fixture.source_root("pi");
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open pi source for append");
        file.write_all(&[0xff, 0xfe, b'\n'])
            .expect("append invalid UTF-8");
        fixture
    }

    pub fn variant_same_length_mutation(&self) -> Self {
        let fixture = self.clone_root();
        let path = fixture.source_root("pi");
        let bytes = fs::read(&path).expect("read pi source");
        let needle = PI_SENTINEL.as_bytes();
        let at = bytes
            .windows(needle.len())
            .position(|window| window == needle)
            .expect("pi sentinel present");
        let mut mutated = bytes.clone();
        mutated[at + needle.len() - 1] = b'9';
        assert_eq!(mutated.len(), bytes.len());
        fs::write(&path, &mutated).expect("write mutated pi source");
        fixture
    }

    pub fn variant_oversized_header(&self) -> Self {
        let fixture = self.clone_root();
        let path = fixture.source_root("codex");
        let text = fs::read_to_string(&path).expect("read codex source");
        let mut lines = text.lines().map(str::to_owned).collect::<Vec<_>>();
        let header: Value = serde_json::from_str(&lines[0]).expect("parse codex header");
        let mut header = header;
        header["payload"]["padding"] = json!("x".repeat(1024 * 1024 + 4096));
        lines[0] = header.to_string();
        assert!(lines[0].len() > 256 * 1024);
        fs::write(&path, format!("{}\n", lines.join("\n"))).expect("write oversized codex source");
        fixture
    }

    /// Replace the named Pi session with 101 ordered user prompts whose
    /// indices 50 and 51 share one timestamp (a time tie).
    pub fn prompts_101(&self) -> Self {
        let fixture = self.clone_root();
        let path = fixture.source_root("pi");
        let mut text = String::new();
        text.push_str(&line(json!({
            "type": "session", "id": PI_SESSION, "timestamp": BASE_TS,
            "cwd": fixture.workspace().to_string_lossy(),
        })));
        text.push_str(&line(json!({
            "type": "session_info", "sessionId": PI_SESSION, "name": PI_TITLE,
        })));
        for (index, turn_id) in expected_101_turn_ids().iter().enumerate() {
            text.push_str(&line(json!({
                "type": "message", "id": turn_id,
                "timestamp": timestamp_101(index),
                "message": {
                    "role": "user",
                    "content": format!("synthetic prompt {index:03} {PI_SENTINEL}-{index:03}"),
                },
            })));
        }
        fs::write(&path, text).expect("write 101-prompt pi source");
        fixture
    }

    /// Write a pinned-adapter catalog + version-2 collection config for one
    /// provider through the regular configured route. Returns (config, db).
    pub fn write_collection_config(
        &self,
        provider: &str,
        plugin_host: &Path,
        adapter: &Path,
    ) -> (PathBuf, PathBuf) {
        let entry = self.provider(provider);
        let dir = self.root.join("state").join(provider);
        fs::create_dir_all(&dir).expect("create collection state directory");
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
            .expect("write fixture catalog"),
        )
        .expect("write fixture catalog");
        let config = dir.join("config.json");
        fs::write(
            &config,
            serde_json::to_vec(&json!({
                "version": 2,
                "plugin_host": plugin_host,
                "plugin_catalog": catalog,
                "sources": [{
                    "plugin_id": entry.plugin_id,
                    "source_id": entry.source_id,
                    "source_root": self.source_root(provider),
                }],
            }))
            .expect("write fixture config"),
        )
        .expect("write fixture config");
        (config, dir.join("history.sqlite"))
    }

    pub fn synthetic_registration_json(&self) -> Value {
        json!({
            "plugin_id": SYNTHETIC_PLUGIN_ID,
            "roster_format": "pi-session-info/1",
            "default_plugin": SYNTHETIC_PLUGIN_ID,
            "source_id": "fixture.synthetic-003",
            "session_id": PI_SESSION,
        })
    }

    fn populate(&mut self) {
        fs::create_dir_all(self.home()).expect("create fixture home");
        fs::create_dir_all(self.workspace()).expect("create fixture workspace");
        self.write_codex();
        self.write_claude();
        self.write_pi();
        let workspace = self.workspace();
        let (writer, base_ms) =
            create_opencode_db(&self.source_root("opencode"), &workspace, OPENCODE_TITLE);
        self.opencode_writer = Some(writer);
        self.opencode_base_ms = base_ms;
        self.write_kiro();
    }

    fn write_codex(&self) {
        let path = self.source_root("codex");
        fs::create_dir_all(path.parent().unwrap()).expect("create codex sessions directory");
        let workspace = self.workspace().to_string_lossy().into_owned();
        let rows = [
            line(json!({
                "type": "session_meta", "timestamp": BASE_TS,
                "payload": {"id": CODEX_SESSION, "cwd": workspace, "model_provider": "fixture-provider", "source": "cli"},
            })),
            line(json!({
                "type": "event_msg", "timestamp": BASE_TS,
                "payload": {"type": "task_started", "turn_id": CODEX_TURN},
            })),
            line(json!({
                "type": "event_msg", "timestamp": "2026-11-20T12:00:01Z",
                "payload": {"type": "item_completed", "thread_id": CODEX_SESSION, "turn_id": CODEX_TURN,
                    "item": {"type": "UserMessage", "content": [{"type": "text", "text": CODEX_PROMPT}]}},
            })),
            line(json!({
                "type": "event_msg", "timestamp": "2026-11-20T12:00:02Z",
                "payload": {"type": "task_complete", "turn_id": CODEX_TURN},
            })),
        ]
        .concat();
        fs::write(&path, rows).expect("write codex rollout");
        let codex_home = self.home().join(".codex");
        fs::write(
            codex_home.join("session_index.jsonl"),
            line(json!({
                "id": CODEX_SESSION, "thread_name": "Codex index title",
                "updated_at": "2026-11-20T12:00:02Z",
            })),
        )
        .expect("write codex index");
        let state = self.codex_state_db();
        let db = rusqlite::Connection::open(&state).expect("create codex state db");
        db.execute_batch(
            "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT, title TEXT, \
             name TEXT, cwd TEXT, agent_nickname TEXT, agent_role TEXT, agent_path TEXT, \
             model_provider TEXT, updated_at_ms INTEGER, first_user_message TEXT);",
        )
        .expect("create codex threads table");
        db.execute(
            "INSERT INTO threads VALUES (?1, ?2, NULL, ?3, ?4, NULL, NULL, NULL, \
             'fixture-provider', ?5, ?6)",
            rusqlite::params![
                CODEX_SESSION,
                path.to_string_lossy(),
                CODEX_TITLE,
                workspace,
                BASE_MS + 2_000,
                CODEX_PROMPT,
            ],
        )
        .expect("insert codex thread row");
        drop(db);
    }

    fn write_claude(&self) {
        let path = self.source_root("claude");
        fs::create_dir_all(path.parent().unwrap()).expect("create claude projects directory");
        let workspace = self.workspace().to_string_lossy().into_owned();
        let rows = [
            line(json!({"type": "summary", "sessionId": CLAUDE_SESSION})),
            line(json!({
                "type": "user", "sessionId": CLAUDE_SESSION, "uuid": CLAUDE_TURN,
                "timestamp": BASE_TS, "cwd": workspace,
                "message": {"role": "user", "content": CLAUDE_PROMPT},
            })),
            line(json!({
                "type": "user", "sessionId": CLAUDE_SESSION, "uuid": "claude-meta-001",
                "isMeta": true, "timestamp": "2026-11-20T12:00:01Z",
                "message": {"role": "user", "content": "synthetic metadata"},
            })),
            line(json!({
                "type": "custom-title", "sessionId": CLAUDE_SESSION,
                "customTitle": CLAUDE_TITLE,
            })),
            line(json!({
                "type": "ai-title", "sessionId": CLAUDE_SESSION,
                "aiTitle": "Claude inferred title",
            })),
        ]
        .concat();
        fs::write(&path, rows).expect("write claude transcript");
    }

    fn write_pi(&self) {
        let workspace = self.workspace().to_string_lossy().into_owned();
        let named = self.source_root("pi");
        fs::create_dir_all(named.parent().unwrap()).expect("create pi sessions directory");
        let rows = [
            line(json!({
                "type": "session", "id": PI_SESSION, "timestamp": BASE_TS, "cwd": workspace,
            })),
            line(json!({
                "type": "session_info", "sessionId": PI_SESSION, "name": PI_TITLE,
            })),
            line(json!({
                "type": "message", "id": PI_TURN, "timestamp": BASE_TS,
                "message": {"role": "user", "content": PI_PROMPT},
            })),
            line(json!({
                "type": "message", "id": "pi-asst-001", "timestamp": "2026-11-20T12:00:01Z",
                "message": {"role": "assistant", "stopReason": "stop", "content": []},
            })),
        ]
        .concat();
        fs::write(&named, rows).expect("write pi session");
        let unnamed = self.pi_unnamed_root();
        let rows = [
            line(json!({
                "type": "session", "id": PI_UNNAMED_SESSION, "timestamp": BASE_TS,
                "cwd": workspace,
            })),
            line(json!({
                "type": "message", "id": "pi-unnamed-turn-001", "timestamp": BASE_TS,
                "message": {"role": "user", "content": "unnamed pi prompt second"},
            })),
        ]
        .concat();
        fs::write(&unnamed, rows).expect("write unnamed pi session");
    }

    fn write_kiro(&self) {
        let path = self.source_root("kiro");
        fs::create_dir_all(path.parent().unwrap()).expect("create kiro session directory");
        let rows = [
            line(json!({
                "id": KIRO_TURN, "timestamp": BASE_TS,
                "payload": {"type": "user", "content": KIRO_PROMPT},
            })),
            line(json!({
                "id": "kiro-steer-001", "timestamp": "2026-11-20T12:00:01Z",
                "payload": {"type": "user", "source": "steer", "content": "synthetic steering"},
            })),
        ]
        .concat();
        fs::write(&path, rows).expect("write kiro messages");
        let worker = self.home().join(format!(
            ".kiro/sessions/sess_003p003/sub-executions/{KIRO_WORKER}.jsonl"
        ));
        fs::create_dir_all(worker.parent().unwrap()).expect("create kiro sub-executions directory");
        fs::write(
            &worker,
            line(json!({
                "id": "kiro-worker-turn-001", "timestamp": BASE_TS,
                "payload": {"type": "user", "content": "kiro worker prompt second"},
            })),
        )
        .expect("write kiro worker messages");
    }
}

impl Drop for FixtureRoot {
    fn drop(&mut self) {
        // Only roots this factory created (unique temp names) are removed.
        let owned = self
            .root
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("agenturm-macos-fixtures-"));
        if owned && self.root != std::env::temp_dir() {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}

pub fn expected_101_turn_ids() -> Vec<String> {
    (0..101).map(|index| format!("prompt-{index:03}")).collect()
}

pub fn timestamp_101(index: usize) -> String {
    // Indices 50 and 51 share one timestamp: the deliberate time tie.
    let effective = if index == 51 { 50 } else { index };
    format!("2026-11-20T12:{:02}:{:02}Z", effective / 60, effective % 60)
}

pub fn manifest_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-support/fixtures/macos/expected.json")
}

fn create_opencode_db(path: &Path, workspace: &Path, title: &str) -> (rusqlite::Connection, i64) {
    fs::create_dir_all(path.parent().unwrap()).expect("create opencode directory");
    let db = rusqlite::Connection::open(path).expect("create opencode db");
    db.pragma_update(None, "journal_mode", "WAL")
        .expect("enable WAL for opencode fixture");
    db.pragma_update(None, "wal_autocheckpoint", 0)
        .expect("keep fixture rows in the live WAL");
    db.execute_batch(
        "CREATE TABLE session_v2(id TEXT PRIMARY KEY, title TEXT, directory TEXT, \
           time_created INTEGER, time_updated INTEGER);
         CREATE TABLE session_message(id TEXT, session_id TEXT, type TEXT, seq INTEGER, \
           time_created INTEGER, time_updated INTEGER, data TEXT);
         CREATE TABLE session_part(message_id TEXT, session_id TEXT, ordinal INTEGER, \
           type TEXT, call_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
         CREATE TABLE part(id TEXT, message_id TEXT, session_id TEXT, \
           time_created INTEGER, time_updated INTEGER, data TEXT);",
    )
    .expect("create opencode tables");
    let workspace = workspace.to_string_lossy().into_owned();
    let now_ms = i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_millis(),
    )
    .expect("build time fits i64 milliseconds");
    db.execute(
        "INSERT INTO session_v2 VALUES (?1, ?2, ?3, ?4, ?5), (?6, NULL, ?3, ?4, ?7)",
        rusqlite::params![
            OPENCODE_SESSION,
            title,
            workspace,
            now_ms - 120_000,
            now_ms,
            OPENCODE_UNNAMED_SESSION,
            now_ms - 118_000,
        ],
    )
    .expect("insert opencode sessions");
    {
        let mut message = db
            .prepare("INSERT INTO session_message VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6)")
            .expect("prepare opencode messages");
        let mut insert = |id: &str, session: &str, kind: &str, seq: i64, ms: i64, data: &str| {
            message
                .execute(rusqlite::params![id, session, kind, seq, ms, data])
                .expect("insert opencode message");
        };
        insert(
            "msg_open",
            OPENCODE_SESSION,
            "idle",
            1,
            now_ms - 120_000,
            r#"{"outcome":"succeeded"}"#,
        );
        insert(
            "msg_user",
            OPENCODE_SESSION,
            "user",
            2,
            now_ms - 119_000,
            &json!({"text": OPENCODE_PROMPT}).to_string(),
        );
        insert(
            "msg_asst",
            OPENCODE_SESSION,
            "assistant",
            3,
            now_ms - 118_500,
            "{}",
        );
        insert(
            "msg_end",
            OPENCODE_SESSION,
            "idle",
            4,
            now_ms - 118_000,
            r#"{"outcome":"succeeded"}"#,
        );
        insert(
            "msg_u_open",
            OPENCODE_UNNAMED_SESSION,
            "idle",
            1,
            now_ms - 120_000,
            r#"{"outcome":"succeeded"}"#,
        );
        insert(
            "msg_u_user",
            OPENCODE_UNNAMED_SESSION,
            "user",
            2,
            now_ms - 119_000,
            r#"{"text":"unnamed opencode prompt"}"#,
        );
        insert(
            "msg_u_end",
            OPENCODE_UNNAMED_SESSION,
            "idle",
            3,
            now_ms - 118_000,
            r#"{"outcome":"succeeded"}"#,
        );
    }
    // The writer stays open (returned) so the WAL sidecars remain live.
    (db, now_ms)
}

fn line(value: Value) -> String {
    format!("{value}\n")
}

fn unique_root() -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos();
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "agenturm-macos-fixtures-{}-{nonce}-{sequence}",
        std::process::id()
    ))
}

fn copy_tree(source: &Path, target: &Path) {
    fs::create_dir_all(target).expect("create fixture clone root");
    let mut stack = vec![source.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).expect("read fixture clone directory") {
            let entry = entry.expect("read fixture clone entry");
            let from = entry.path();
            let relative = from
                .strip_prefix(source)
                .expect("clone entry under source")
                .to_path_buf();
            let to = target.join(&relative);
            let metadata = entry.metadata().expect("clone entry metadata");
            if metadata.is_dir() {
                fs::create_dir_all(&to).expect("create fixture clone directory");
                stack.push(from);
            } else if metadata.file_type().is_symlink() {
                let destination = fs::read_link(&from).expect("read fixture symlink");
                #[cfg(unix)]
                std::os::unix::fs::symlink(&destination, &to).expect("clone fixture symlink");
                #[cfg(not(unix))]
                let _ = destination;
            } else {
                fs::copy(&from, &to).expect("copy fixture file");
            }
        }
    }
}
