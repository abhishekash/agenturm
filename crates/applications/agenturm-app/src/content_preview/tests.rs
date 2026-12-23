use super::*;
use crate::prompt_history::PromptReadScope;
use agenturm_content::ResolvedSource;
use agenturm_kernel::{Observation, ObservationIdentity, ObservationKind, ObservationStore};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[path = "../../tests/support/macos_fixtures.rs"]
#[allow(dead_code)]
mod macos_fixtures;
use macos_fixtures::*;

struct Fixture {
    root: PathBuf,
    resolved: ResolvedSource,
}

impl Fixture {
    fn new() -> Self {
        use std::io::ErrorKind;
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = loop {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
            let candidate = std::env::temp_dir().join(format!(
                "agenturm-default-prompts-{}-{nonce}-{sequence}",
                std::process::id()
            ));
            match fs::create_dir(&candidate) {
                Ok(()) => {
                    break fs::canonicalize(&candidate)
                        .expect("canonicalize default prompt fixture root");
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create default prompt fixture root: {error}"),
            }
        };
        let source_root = root.join("session.jsonl");
        fs::write(&source_root, "{\"type\":\"session\",\"id\":\"fixture\"}\n").unwrap();
        Self {
            resolved: ResolvedSource {
                source_id: "harness.pi".into(),
                plugin_id: "example.rust-pi-harness".into(),
                plugin_host: root.join("plugin-host"),
                adapter: root.join("adapter"),
                artifact_sha256: Some("a".repeat(64)),
                features: Some(vec!["source-adapter/1".into(), "configured-root/1".into()]),
                source_root,
            },
            root,
        }
    }

    fn list(
        &self,
        store: Option<&Store>,
        session: &str,
        worker: Option<&str>,
    ) -> Vec<PromptReference> {
        list_user_prompts(
            &self.root.join("history.sqlite"),
            self,
            &ExtensionId::parse("harness.pi").unwrap(),
            session,
            worker,
            store,
        )
        .unwrap()
    }

    fn scope(&self) -> agenturm_store::ContentGrantScope {
        agenturm_content::bind(
            &super::source_resolver(self),
            &ExtensionId::parse("harness.pi").unwrap(),
            None,
        )
        .unwrap()
        .scope()
        .clone()
    }
}

impl ContentSourceConfig for Fixture {
    fn resolve_content_source(&self, id: &ExtensionId) -> Result<ResolvedSource, String> {
        if id.as_str() != self.resolved.source_id {
            return Err("Source is not configured".into());
        }
        Ok(self.resolved.clone())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

#[test]
fn local_prompt_listing_needs_no_grant_even_after_a_prior_revocation() {
    let mut fixture = Fixture::new();
    let db = fixture.root.join("history.sqlite");
    let mut store = Store::open_collector(&db).unwrap();
    let scope = fixture.scope();
    assert!(fixture.list(Some(&store), "fixture", None).is_empty());
    assert!(store.current_content_grant(&scope).unwrap().is_none());
    let result = crate::cockpit_workflows::execute_prompt_with_config(
        &db,
        Some(&store),
        agenturm_ui::WorkCommand::Prompts(agenturm_ui::WorkAnchor {
            source: "harness.pi".into(),
            session: "fixture".into(),
            worker: None,
            turn: None,
        }),
        Some(&fixture),
    )
    .unwrap();
    let agenturm_ui::WorkResult::PromptHistory(page) = result else {
        panic!("prompt page")
    };
    assert_eq!(
        page.availability,
        agenturm_ui::PromptAvailability::Available
    );
    assert!(fixture.list(Some(&store), "fixture", None).is_empty());
    assert!(store.current_content_grant(&scope).unwrap().is_none());
    // Source-binding changes and old content revocations do not gate prompts.
    fixture.resolved.artifact_sha256 = Some("b".repeat(64));
    assert!(fixture.list(Some(&store), "fixture", None).is_empty());
    let changed_scope = fixture.scope();
    assert!(store.current_content_grant(&scope).unwrap().is_none());
    assert!(
        store
            .current_content_grant(&changed_scope)
            .unwrap()
            .is_none()
    );
    fixture.resolved.artifact_sha256 = Some("a".repeat(64));
    store.grant_content(&scope).unwrap();
    store
        .revoke_content(scope.source_id(), scope.kind())
        .unwrap();
    assert!(fixture.list(Some(&store), "fixture", None).is_empty());
    assert!(store.current_content_grant(&scope).unwrap().is_none());
}

#[test]
fn local_prompt_access_proves_exact_committed_bytes_and_scope() {
    let (Some(host), Some(adapter)) = (
        std::env::var_os("AGENTURM_RUNTIME_PLUGIN_HOST"),
        std::env::var_os("AGENTURM_RUNTIME_PI_ADAPTER"),
    ) else {
        eprintln!("set plugin host and Pi adapter paths to run real local-prompt proof test");
        return;
    };
    let mut fixture = Fixture::new();
    fs::copy(adapter, &fixture.resolved.adapter).unwrap();
    fixture.resolved.plugin_host = host.into();
    fixture.resolved.artifact_sha256 = Some(format!(
        "{:x}",
        Sha256::digest(fs::read(&fixture.resolved.adapter).unwrap())
    ));
    fs::write(&fixture.resolved.source_root, concat!(
        "{\"type\":\"session\",\"id\":\"fixture\"}\n",
        "{\"type\":\"message\",\"id\":\"turn-safe\",\"timestamp\":\"2026-11-20T12:00:00Z\",\"message\":{\"role\":\"user\",\"content\":\"review synthetic changes\"}}\n",
        "{\"type\":\"message\",\"id\":\"turn-secret\",\"timestamp\":\"2026-11-20T12:00:01Z\",\"message\":{\"role\":\"user\",\"content\":\"API_KEY=fixture-private-value\"}}\n",
    )).unwrap();
    let catalog = fixture.root.join("catalog.json");
    fs::write(&catalog, serde_json::to_vec(&json!({
        "version": 1, "plugins": [{
            "plugin_id": fixture.resolved.plugin_id, "adapter": fixture.resolved.adapter,
            "sha256": fixture.resolved.artifact_sha256, "protocol": 1,
            "features": fixture.resolved.features, "observation_format": "agenturm-observations/1",
        }],
    })).unwrap()).unwrap();
    let config = fixture.root.join("config.json");
    fs::write(&config, serde_json::to_vec(&json!({
        "version": 2, "plugin_host": fixture.resolved.plugin_host, "plugin_catalog": catalog,
        "sources": [{"plugin_id": fixture.resolved.plugin_id, "source_root": fixture.resolved.source_root, "source_id": fixture.resolved.source_id}],
    })).unwrap()).unwrap();
    let db = fixture.root.join("history.sqlite");
    let report = crate::execute_collect(&crate::ConfiguredCollectOptions {
        config,
        db: db.clone(),
        watch_interval: None,
    })
    .unwrap();
    assert!(!report.has_failures(), "{report:?}");
    let mut store = Store::open_collector(&db).unwrap();
    let references = fixture.list(Some(&store), "fixture", None);
    assert_eq!(
        references.len(),
        2,
        "local prompts are not credential-filtered"
    );
    assert_eq!(references[0].turn_id, "turn-safe");
    assert_eq!(fixture.list(Some(&store), "other-session", None), vec![]);
    assert_eq!(
        fixture.list(Some(&store), "fixture", Some("other-worker")),
        vec![]
    );
    let scope = fixture.scope();
    let reference = references
        .iter()
        .find(|item| item.turn_id == "turn-safe")
        .unwrap();
    let mut output = Vec::new();
    let reveal = |output: &mut Vec<u8>, store: Option<&Store>| {
        reveal_user_prompt(
            &db,
            &fixture,
            &ExtensionId::parse("harness.pi").unwrap(),
            PromptSelection {
                session_id: "fixture",
                worker_id: None,
                event_id: &reference.event_id,
                revision: reference.revision,
                snapshot_id: reference.snapshot_id,
                history_identity: reference.history_identity.as_deref(),
            },
            output,
            store,
        )
    };
    reveal(&mut output, Some(&store)).unwrap();
    assert!(
        String::from_utf8(output)
            .unwrap()
            .contains("review synthetic changes")
    );
    let secret_reference = references
        .iter()
        .find(|item| item.turn_id == "turn-secret")
        .unwrap();
    let mut secret_output = Vec::new();
    reveal_user_prompt(
        &db,
        &fixture,
        &ExtensionId::parse("harness.pi").unwrap(),
        PromptSelection {
            session_id: "fixture",
            worker_id: None,
            event_id: &secret_reference.event_id,
            revision: secret_reference.revision,
            snapshot_id: secret_reference.snapshot_id,
            history_identity: secret_reference.history_identity.as_deref(),
        },
        &mut secret_output,
        Some(&store),
    )
    .unwrap();
    assert!(
        String::from_utf8(secret_output)
            .unwrap()
            .contains("API_KEY=fixture-private-value")
    );
    store.grant_content(&scope).unwrap();
    store
        .revoke_content(scope.source_id(), scope.kind())
        .unwrap();
    let mut after_revoke = Vec::new();
    store
        .with_user_content_fence(|_| {
            // A write transaction (as well as the process lease) is already held.
            // The local prompt path must still list and read on its own connection.
            assert_eq!(fixture.list(None, "fixture", None).len(), 2);
            reveal(&mut after_revoke, None).unwrap();
        })
        .unwrap();
    assert!(
        String::from_utf8(after_revoke)
            .unwrap()
            .contains("review synthetic changes")
    );
    let bytes = fs::read_to_string(&fixture.resolved.source_root).unwrap();
    fs::write(
        &fixture.resolved.source_root,
        bytes.replace("review synthetic changes", "review synthetic updates"),
    )
    .unwrap();
    let mut changed_output = Vec::new();
    assert!(reveal(&mut changed_output, None).is_err());
    assert!(
        changed_output.is_empty(),
        "a prompt read still requires the exact committed-byte proof"
    );
}

struct PromptFixture {
    root: FixtureRoot,
    resolved: BTreeMap<String, ResolvedSource>,
    db: PathBuf,
}

impl PromptFixture {
    fn new(root: FixtureRoot) -> Self {
        let db = root.root().join("history.sqlite");
        Self {
            root,
            resolved: BTreeMap::new(),
            db,
        }
    }

    fn add_provider(&mut self, provider: &str) {
        let entry = self.root.provider(provider);
        self.add_source(entry.source_id, provider, self.root.source_root(provider));
    }

    fn add_source(&mut self, source_id: &str, provider: &str, source_root: PathBuf) {
        let entry = self.root.provider(provider);
        self.resolved.insert(
            source_id.to_owned(),
            ResolvedSource {
                source_id: source_id.into(),
                plugin_id: entry.plugin_id.into(),
                plugin_host: self.root.root().join("plugin-host"),
                adapter: self.root.root().join("adapter"),
                artifact_sha256: Some("a".repeat(64)),
                features: Some(vec!["source-adapter/1".into(), "configured-root/1".into()]),
                source_root,
            },
        );
    }

    fn open_store(&self) -> Store {
        Store::open_collector(&self.db).unwrap()
    }

    fn source(&self, source_id: &str) -> ExtensionId {
        ExtensionId::parse(source_id).unwrap()
    }
}

impl ContentSourceConfig for PromptFixture {
    fn resolve_content_source(&self, id: &ExtensionId) -> Result<ResolvedSource, String> {
        self.resolved
            .get(id.as_str())
            .cloned()
            .ok_or_else(|| "Source is not configured".into())
    }
}

#[derive(Clone)]
struct PiPrompt {
    event_id: String,
    turn_id: String,
    observed_at_unix_ns: u64,
}

fn sha_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn timestamp_ns(value: &str) -> u64 {
    let parsed =
        time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339).unwrap();
    u64::try_from(parsed.unix_timestamp_nanos()).unwrap()
}

fn pi_file_proof(path: &Path) -> (String, String) {
    let bytes = fs::read(path).unwrap();
    let metadata = fs::metadata(path).unwrap();
    let header_end = bytes
        .iter()
        .position(|byte| *byte == b'\n')
        .map_or(bytes.len(), |index| index + 1);
    let header_digest = sha_hex(&bytes[..header_end]);
    let generation =
        sha_hex(format!("{}:{}:{header_digest}", metadata.dev(), metadata.ino()).as_bytes());
    let cursor = format!(
        "v2:{}:{}:{}:{}:{header_digest}:{generation}:fixture",
        metadata.dev(),
        metadata.ino(),
        bytes.len(),
        sha_hex(&bytes)
    );
    (cursor, generation)
}

fn write_pi_transcript(
    fixture: &PromptFixture,
    path: &Path,
    session_id: &str,
    worker_id: Option<&str>,
    rows: &[(&str, &str, &str)],
) -> (String, Vec<PiPrompt>) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let mut header = json!({
        "type": "session",
        "id": session_id,
        "timestamp": "2026-11-20T12:00:00Z",
        "cwd": fixture.root.workspace().to_string_lossy(),
    });
    if let Some(worker) = worker_id {
        header["agentId"] = json!(worker);
    }
    let mut text = format!("{header}\n");
    for (turn_id, timestamp, prompt) in rows {
        text.push_str(&format!(
            "{}\n",
            json!({
                "type": "message",
                "id": turn_id,
                "timestamp": timestamp,
                "message": {"role": "user", "content": prompt},
            })
        ));
    }
    fs::write(path, text).unwrap();
    let (cursor, generation) = pi_file_proof(path);
    let prompts = rows
        .iter()
        .map(|(turn_id, timestamp, _)| PiPrompt {
            event_id: format!("pi:{generation}:{turn_id}:message"),
            turn_id: (*turn_id).to_owned(),
            observed_at_unix_ns: timestamp_ns(timestamp),
        })
        .collect();
    (cursor, prompts)
}

fn commit_pi_prompts(
    store: &mut Store,
    source_id: &str,
    session_id: &str,
    worker_id: Option<&str>,
    cursor: &str,
    prompts: &[PiPrompt],
) {
    let observations = prompts
        .iter()
        .map(|prompt| {
            let mut identity = ObservationIdentity::session(session_id);
            identity.worker_id = worker_id.map(str::to_owned);
            identity.turn_id = Some(prompt.turn_id.clone());
            Observation {
                harness_id: ExtensionId::parse(source_id).unwrap(),
                event_id: prompt.event_id.clone(),
                revision: 0,
                identity,
                observed_at_unix_ns: prompt.observed_at_unix_ns,
                kind: ObservationKind::Message {
                    role: "user".into(),
                },
            }
        })
        .collect::<Vec<_>>();
    ObservationStore::commit(store, source_id, None, cursor, &observations).unwrap();
}

fn seed_single_pi_prompt(
    fixture: &mut PromptFixture,
    source_id: &str,
    session_id: &str,
    worker_id: Option<&str>,
    turn_id: &str,
    prompt: &str,
) -> PromptReference {
    fixture.add_source(source_id, "pi", fixture.root.source_root("pi").clone());
    let (cursor, prompts) = write_pi_transcript(
        fixture,
        &fixture.root.source_root("pi"),
        session_id,
        worker_id,
        &[(turn_id, "2026-11-20T12:00:00Z", prompt)],
    );
    {
        let mut store = fixture.open_store();
        commit_pi_prompts(
            &mut store, source_id, session_id, worker_id, &cursor, &prompts,
        );
    }
    let source = fixture.source(source_id);
    let references =
        list_user_prompts(&fixture.db, fixture, &source, session_id, worker_id, None).unwrap();
    assert_eq!(references.len(), 1);
    references.into_iter().next().unwrap()
}

fn seed_101_prompts(fixture: &mut PromptFixture) -> Vec<PiPrompt> {
    fixture.add_provider("pi");
    let path = fixture.root.source_root("pi");
    let (cursor, generation) = pi_file_proof(&path);
    let prompts = expected_101_turn_ids()
        .into_iter()
        .enumerate()
        .map(|(index, turn_id)| PiPrompt {
            event_id: format!("pi:{generation}:{turn_id}:message"),
            turn_id,
            observed_at_unix_ns: timestamp_ns(&timestamp_101(index)),
        })
        .collect::<Vec<_>>();
    {
        let mut store = fixture.open_store();
        commit_pi_prompts(
            &mut store,
            "harness.pi",
            PI_SESSION,
            None,
            &cursor,
            &prompts,
        );
    }
    prompts
}

fn prompt_read_scope<'a>(
    source: &'a ExtensionId,
    session: &'a str,
    worker: Option<&'a str>,
    turn: Option<&'a str>,
) -> PromptReadScope<'a> {
    PromptReadScope {
        source,
        session,
        worker,
        turn,
    }
}

fn load_prompt_page(
    fixture: &PromptFixture,
    source: &ExtensionId,
    session: &str,
) -> Result<crate::prompt_history::PromptPage, crate::prompt_history::PromptHistoryError> {
    crate::prompt_history::load_page(
        &fixture.db,
        fixture,
        prompt_read_scope(source, session, None, None),
        None,
        crate::prompt_history::DEFAULT_PROMPT_PAGE,
        None,
    )
}

fn prompt_selection<'a>(
    reference: &'a PromptReference,
    session_id: &'a str,
    worker_id: Option<&'a str>,
    history_identity: Option<&'a str>,
) -> PromptSelection<'a> {
    PromptSelection {
        session_id,
        worker_id,
        event_id: &reference.event_id,
        revision: reference.revision,
        snapshot_id: reference.snapshot_id,
        history_identity,
    }
}

#[test]
fn unicode_multiline_prompt_lists_and_reveals_exactly_without_a_grant() {
    let prompt = "Line one — café 🚀\nLine two: λ値\nLine three \"quoted\"";
    let mut fixture = PromptFixture::new(FixtureRoot::build());
    let reference = seed_single_pi_prompt(
        &mut fixture,
        "harness.pi",
        PI_SESSION,
        None,
        "unicode-turn",
        prompt,
    );
    assert_eq!(reference.turn_id, "unicode-turn");
    let source = fixture.source("harness.pi");
    let page = crate::prompt_history::load_page(
        &fixture.db,
        &fixture,
        prompt_read_scope(&source, PI_SESSION, None, None),
        None,
        crate::prompt_history::DEFAULT_PROMPT_PAGE,
        None,
    )
    .unwrap();
    assert_eq!(page.requests.len(), 1);
    assert_eq!(page.retained, 1);
    assert!(!page.limited);
    assert_eq!(page.requests[0].turn_id, "unicode-turn");
    assert_eq!(page.requests[0].event_id, reference.event_id);
    assert_eq!(page.requests[0].snapshot_id, reference.snapshot_id);
    assert_eq!(
        page.requests[0].history_identity,
        reference.history_identity
    );

    let mut output = Vec::new();
    reveal_user_prompt(
        &fixture.db,
        &fixture,
        &source,
        PromptSelection {
            session_id: PI_SESSION,
            worker_id: None,
            event_id: &reference.event_id,
            revision: reference.revision,
            snapshot_id: reference.snapshot_id,
            history_identity: reference.history_identity.as_deref(),
        },
        &mut output,
        None,
    )
    .unwrap();
    assert_eq!(
        serde_json::from_slice::<String>(&output).unwrap(),
        prompt,
        "the exact Unicode multiline prompt is delivered"
    );
    let grants: i64 = rusqlite::Connection::open(&fixture.db)
        .unwrap()
        .query_row("SELECT COUNT(*) FROM agenturm_content_grants", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(grants, 0, "an ordinary prompt read creates no grant");
}

#[test]
fn prompt_history_pages_101_prompts_with_a_timestamp_tie_and_exact_turns() {
    let mut fixture = PromptFixture::new(FixtureRoot::build().prompts_101());
    let seeded = seed_101_prompts(&mut fixture);
    assert_eq!(seeded.len(), 101);
    let source = fixture.source("harness.pi");
    let first = crate::prompt_history::load_page(
        &fixture.db,
        &fixture,
        PromptReadScope {
            source: &source,
            session: PI_SESSION,
            worker: None,
            turn: None,
        },
        None,
        crate::prompt_history::DEFAULT_PROMPT_PAGE,
        None,
    )
    .unwrap();
    assert_eq!(first.requests.len(), 100);
    assert_eq!(first.retained, 101);
    assert!(!first.limited);
    assert_eq!(first.requests[0].turn_id, "prompt-100");
    let tie_left = first
        .requests
        .iter()
        .position(|row| row.turn_id == "prompt-051")
        .unwrap();
    let tie_right = first
        .requests
        .iter()
        .position(|row| row.turn_id == "prompt-050")
        .unwrap();
    assert_eq!(tie_left + 1, tie_right, "tie order is deterministic");
    assert_eq!(
        first.requests[tie_left].observed_at_unix_ns,
        first.requests[tie_right].observed_at_unix_ns
    );
    let cursor = first.older.clone().unwrap();
    assert!(cursor.observed_at_unix_ns > 0);
    let second = crate::prompt_history::load_page(
        &fixture.db,
        &fixture,
        PromptReadScope {
            source: &source,
            session: PI_SESSION,
            worker: None,
            turn: None,
        },
        Some(&cursor),
        crate::prompt_history::DEFAULT_PROMPT_PAGE,
        None,
    )
    .unwrap();
    assert_eq!(second.requests.len(), 1);
    assert_eq!(second.requests[0].turn_id, "prompt-000");
    assert!(second.older.is_none());
    let all = first
        .requests
        .iter()
        .chain(second.requests.iter())
        .map(|row| row.turn_id.clone())
        .collect::<Vec<_>>();
    let mut expected = expected_101_turn_ids();
    expected.reverse();
    assert_eq!(all, expected, "no pages skip or repeat a prompt");

    let exact_turn = crate::prompt_history::load_page(
        &fixture.db,
        &fixture,
        PromptReadScope {
            source: &source,
            session: PI_SESSION,
            worker: None,
            turn: Some("prompt-042"),
        },
        None,
        crate::prompt_history::DEFAULT_PROMPT_PAGE,
        None,
    )
    .unwrap();
    assert_eq!(exact_turn.requests.len(), 1);
    assert_eq!(exact_turn.requests[0].turn_id, "prompt-042");
    let wrong_turn = crate::prompt_history::load_page(
        &fixture.db,
        &fixture,
        PromptReadScope {
            source: &source,
            session: PI_SESSION,
            worker: None,
            turn: Some("prompt-42"),
        },
        None,
        crate::prompt_history::DEFAULT_PROMPT_PAGE,
        None,
    )
    .unwrap();
    assert!(wrong_turn.requests.is_empty());
}

#[test]
fn worker_prompt_scopes_filter_both_workers_exactly() {
    let mut fixture = PromptFixture::new(FixtureRoot::build());
    let worker_a_path = fixture.root.root().join("worker-a.jsonl");
    let worker_b_path = fixture.root.root().join("worker-b.jsonl");
    fixture.add_source("harness.pi", "pi", worker_a_path.clone());
    fixture.add_source("harness.pi.worker", "pi", worker_b_path.clone());
    let (cursor_a, prompts_a) = write_pi_transcript(
        &fixture,
        &worker_a_path,
        PI_SESSION,
        Some("worker-a"),
        &[(
            "turn-worker-a",
            "2026-11-20T12:00:00Z",
            "worker a private prompt",
        )],
    );
    let (cursor_b, prompts_b) = write_pi_transcript(
        &fixture,
        &worker_b_path,
        PI_SESSION,
        Some("worker-b"),
        &[(
            "turn-worker-b",
            "2026-11-20T12:00:01Z",
            "worker b private prompt",
        )],
    );
    {
        let mut store = fixture.open_store();
        commit_pi_prompts(
            &mut store,
            "harness.pi",
            PI_SESSION,
            Some("worker-a"),
            &cursor_a,
            &prompts_a,
        );
        commit_pi_prompts(
            &mut store,
            "harness.pi.worker",
            PI_SESSION,
            Some("worker-b"),
            &cursor_b,
            &prompts_b,
        );
    }
    let source_a = fixture.source("harness.pi");
    let source_b = fixture.source("harness.pi.worker");
    let read = |source: &ExtensionId, worker: Option<&str>| {
        crate::prompt_history::load_page(
            &fixture.db,
            &fixture,
            PromptReadScope {
                source,
                session: PI_SESSION,
                worker,
                turn: None,
            },
            None,
            crate::prompt_history::DEFAULT_PROMPT_PAGE,
            None,
        )
    };
    assert!(read(&source_a, None).unwrap().requests.is_empty());
    assert!(
        read(&source_a, Some("worker-b"))
            .unwrap()
            .requests
            .is_empty()
    );
    let a = read(&source_a, Some("worker-a")).unwrap();
    assert_eq!(a.requests.len(), 1);
    assert_eq!(a.requests[0].turn_id, "turn-worker-a");
    assert!(read(&source_b, None).unwrap().requests.is_empty());
    assert!(
        read(&source_b, Some("worker-a"))
            .unwrap()
            .requests
            .is_empty()
    );
    let b = read(&source_b, Some("worker-b")).unwrap();
    assert_eq!(b.requests.len(), 1);
    assert_eq!(b.requests[0].turn_id, "turn-worker-b");
    assert_ne!(a.requests[0].event_id, b.requests[0].event_id);

    let mut wrong_output = Vec::new();
    let error = reveal_user_prompt(
        &fixture.db,
        &fixture,
        &source_a,
        PromptSelection {
            session_id: PI_SESSION,
            worker_id: Some("worker-b"),
            event_id: &a.requests[0].event_id,
            revision: a.requests[0].revision,
            snapshot_id: a.requests[0].snapshot_id,
            history_identity: a.requests[0].history_identity.as_deref(),
        },
        &mut wrong_output,
        None,
    )
    .unwrap_err();
    assert!(wrong_output.is_empty());
    assert!(!error.contains("worker a private prompt"), "{error}");
}

#[test]
fn missing_denied_empty_changed_and_replaced_sources_stay_distinct() {
    let prompt = "review synthetic prompt SENTINEL_005";
    let mut fixture = PromptFixture::new(FixtureRoot::build());
    let reference = seed_single_pi_prompt(
        &mut fixture,
        "harness.pi",
        PI_SESSION,
        None,
        PI_TURN,
        prompt,
    );
    let source = fixture.source("harness.pi");
    let unconfigured = ExtensionId::parse("harness.unconfigured").unwrap();
    let empty = load_prompt_page(&fixture, &source, "another-session").unwrap();
    assert!(empty.requests.is_empty());
    assert_eq!(empty.retained, 0);
    assert!(!empty.limited);
    let empty_list = list_user_prompts(
        &fixture.db,
        &fixture,
        &source,
        "another-session",
        None,
        None,
    )
    .unwrap();
    assert!(empty_list.is_empty());
    assert_eq!(
        load_prompt_page(&fixture, &source, " ").unwrap_err(),
        crate::prompt_history::PromptHistoryError::MissingIdentity
    );
    let denied = load_prompt_page(&fixture, &unconfigured, PI_SESSION).unwrap_err();
    assert!(
        matches!(
            &denied,
            crate::prompt_history::PromptHistoryError::Denied(reason)
                if reason == "Source is not configured"
        ),
        "{denied:?}"
    );
    let denied_list =
        list_user_prompts(&fixture.db, &fixture, &unconfigured, PI_SESSION, None, None)
            .unwrap_err();
    assert_eq!(denied_list, "Source is not configured");

    let reveal = |output: &mut Vec<u8>, selection: PromptSelection<'_>| {
        reveal_user_prompt(&fixture.db, &fixture, &source, selection, output, None)
    };
    for (session_id, worker_id, history_identity, expected) in [
        (
            "another-session",
            None,
            reference.history_identity.as_deref(),
            "selected revision is unavailable",
        ),
        (
            PI_SESSION,
            Some("other-worker"),
            reference.history_identity.as_deref(),
            "selected revision is unavailable",
        ),
        (PI_SESSION, None, Some("wrong-history"), "different history"),
    ] {
        let mut output = Vec::new();
        let error = reveal(
            &mut output,
            prompt_selection(&reference, session_id, worker_id, history_identity),
        )
        .unwrap_err();
        assert!(output.is_empty(), "{error}");
        assert!(error.contains(expected), "{error}");
        assert!(!error.contains(prompt), "{error}");
    }
    let mut good = Vec::new();
    reveal(
        &mut good,
        prompt_selection(
            &reference,
            PI_SESSION,
            None,
            reference.history_identity.as_deref(),
        ),
    )
    .unwrap();
    assert_eq!(serde_json::from_slice::<String>(&good).unwrap(), prompt);

    // Same-length changed bytes invalidate listing and reveal without echo.
    let path = fixture.root.source_root("pi");
    let bytes = fs::read(&path).unwrap();
    let needle = b"SENTINEL_005";
    let at = bytes
        .windows(needle.len())
        .position(|window| window == needle)
        .unwrap();
    let mut mutated = bytes.clone();
    mutated[at + needle.len() - 1] = b'6';
    assert_eq!(mutated.len(), bytes.len());
    fs::write(&path, &mutated).unwrap();
    assert!(list_user_prompts(&fixture.db, &fixture, &source, PI_SESSION, None, None).is_err());
    let mut changed_output = Vec::new();
    let error = reveal(
        &mut changed_output,
        prompt_selection(
            &reference,
            PI_SESSION,
            None,
            reference.history_identity.as_deref(),
        ),
    )
    .unwrap_err();
    assert!(changed_output.is_empty());
    assert!(error.contains("no longer matches"), "{error}");
    assert!(!error.contains(prompt), "{error}");

    // Restore bytes, then replace the file with a new inode.
    fs::write(&path, &bytes).unwrap();
    let replacement = fixture.root.root().join("replacement.jsonl");
    fs::copy(&path, &replacement).unwrap();
    fs::rename(&replacement, &path).unwrap();
    assert!(list_user_prompts(&fixture.db, &fixture, &source, PI_SESSION, None, None).is_err());
    let mut replaced_output = Vec::new();
    let error = reveal(
        &mut replaced_output,
        prompt_selection(
            &reference,
            PI_SESSION,
            None,
            reference.history_identity.as_deref(),
        ),
    )
    .unwrap_err();
    assert!(replaced_output.is_empty());
    assert!(!error.contains(prompt), "{error}");

    // A missing source is a denial, never an empty history.
    fs::remove_file(&path).unwrap();
    let missing =
        list_user_prompts(&fixture.db, &fixture, &source, PI_SESSION, None, None).unwrap_err();
    assert!(!missing.is_empty());
    let mut missing_output = Vec::new();
    let missing_reveal = reveal(
        &mut missing_output,
        prompt_selection(
            &reference,
            PI_SESSION,
            None,
            reference.history_identity.as_deref(),
        ),
    )
    .unwrap_err();
    assert!(missing_output.is_empty());
    assert!(!missing_reveal.contains(prompt));
}

#[test]
fn history_still_opens_while_another_collector_writes() {
    let prompt = "review while collector writes";
    let mut fixture = PromptFixture::new(FixtureRoot::build());
    let reference = seed_single_pi_prompt(
        &mut fixture,
        "harness.pi",
        PI_SESSION,
        None,
        PI_TURN,
        prompt,
    );
    let source = fixture.source("harness.pi");
    let mut writer = Store::open(&fixture.db).unwrap();
    ObservationStore::commit(
        &mut writer,
        "harness.fixture",
        None,
        "collector-write",
        &[Observation {
            harness_id: ExtensionId::parse("harness.fixture").unwrap(),
            event_id: "other-event".into(),
            revision: 0,
            identity: ObservationIdentity::session("other-session"),
            observed_at_unix_ns: 10,
            kind: ObservationKind::Message {
                role: "user".into(),
            },
        }],
    )
    .unwrap();
    let page = crate::prompt_history::load_page(
        &fixture.db,
        &fixture,
        PromptReadScope {
            source: &source,
            session: PI_SESSION,
            worker: None,
            turn: None,
        },
        None,
        crate::prompt_history::DEFAULT_PROMPT_PAGE,
        None,
    )
    .unwrap();
    assert_eq!(page.requests.len(), 1);
    assert_eq!(page.requests[0].event_id, reference.event_id);
    let mut output = Vec::new();
    reveal_user_prompt(
        &fixture.db,
        &fixture,
        &source,
        PromptSelection {
            session_id: PI_SESSION,
            worker_id: None,
            event_id: &reference.event_id,
            revision: reference.revision,
            snapshot_id: reference.snapshot_id,
            history_identity: reference.history_identity.as_deref(),
        },
        &mut output,
        None,
    )
    .unwrap();
    assert_eq!(serde_json::from_slice::<String>(&output).unwrap(), prompt);
    let result = crate::cockpit_workflows::execute_prompt_with_config(
        &fixture.db,
        None,
        agenturm_ui::WorkCommand::Prompts(agenturm_ui::WorkAnchor {
            source: source.as_str().into(),
            session: PI_SESSION.into(),
            worker: None,
            turn: None,
        }),
        Some(&fixture),
    )
    .unwrap();
    let agenturm_ui::WorkResult::PromptHistory(page) = result else {
        panic!("prompt history page");
    };
    assert_eq!(
        page.availability,
        agenturm_ui::PromptAvailability::Available
    );
    assert_eq!(page.entries.len(), 1);
    drop(writer);
}

fn write_portable_config(fixture: &PromptFixture, source_id: &str, source_root: &Path) -> PathBuf {
    let entry = fixture.root.provider("pi");
    let directory = fixture.root.root().join("portable-config");
    fs::create_dir_all(&directory).unwrap();
    let adapter = directory.join("adapter");
    fs::write(&adapter, b"synthetic-prompt-adapter").unwrap();
    let catalog = directory.join("catalog.json");
    fs::write(
        &catalog,
        serde_json::to_vec(&json!({
            "version": 1,
            "plugins": [{
                "plugin_id": entry.plugin_id,
                "adapter": adapter,
                "sha256": sha_hex(&fs::read(&adapter).unwrap()),
                "protocol": 1,
                "features": ["source-adapter/1", "configured-root/1"],
                "observation_format": "agenturm-observations/1",
            }],
        }))
        .unwrap(),
    )
    .unwrap();
    let config = directory.join("sources.json");
    fs::write(
        &config,
        serde_json::to_vec(&json!({
            "version": 2,
            "plugin_host": fixture.root.root().join("plugin-host"),
            "plugin_catalog": catalog,
            "sources": [{
                "plugin_id": entry.plugin_id,
                "source_id": source_id,
                "source_root": source_root,
            }],
        }))
        .unwrap(),
    )
    .unwrap();
    config
}

fn content_options(args: &[&str]) -> ContentOptions {
    parse(&args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>()).unwrap()
}

#[test]
fn cli_content_list_and_preview_share_the_verified_prompt_callback() {
    let prompt = "CLI prompt line one — ünïcode\nCLI prompt line two";
    let mut fixture = PromptFixture::new(FixtureRoot::build());
    let reference = seed_single_pi_prompt(
        &mut fixture,
        "harness.pi",
        PI_SESSION,
        None,
        PI_TURN,
        prompt,
    );
    let config = write_portable_config(&fixture, "harness.pi", &fixture.root.source_root("pi"));
    let db = fixture.db.to_str().unwrap().to_owned();
    let config_arg = config.to_str().unwrap().to_owned();
    let list = content_options(&[
        "list",
        "--db",
        &db,
        "--source-id",
        "harness.pi",
        "--config",
        &config_arg,
        "--session-id",
        PI_SESSION,
    ]);
    let mut list_output = Vec::new();
    execute_content(&list, &mut list_output).unwrap();
    let listed: Value = serde_json::from_slice(&list_output).unwrap();
    let rows = listed.as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["event_id"], reference.event_id);
    assert_eq!(rows[0]["revision"], 0);
    assert_eq!(rows[0]["turn_id"], PI_TURN);
    assert_eq!(rows[0]["snapshot_id"], json!(reference.snapshot_id));

    let preview = content_options(&[
        "preview",
        "--db",
        &db,
        "--source-id",
        "harness.pi",
        "--config",
        &config_arg,
        "--session-id",
        PI_SESSION,
        "--event-id",
        &reference.event_id,
        "--revision",
        "0",
    ]);
    let mut preview_output = Vec::new();
    execute_content(&preview, &mut preview_output).unwrap();
    assert_eq!(
        serde_json::from_slice::<String>(&preview_output).unwrap(),
        prompt
    );
    let mut wrong_output = Vec::new();
    let wrong = content_options(&[
        "preview",
        "--db",
        &db,
        "--source-id",
        "harness.pi",
        "--config",
        &config_arg,
        "--session-id",
        "wrong-session",
        "--event-id",
        &reference.event_id,
        "--revision",
        "0",
    ]);
    let error = execute_content(&wrong, &mut wrong_output).unwrap_err();
    assert!(wrong_output.is_empty());
    assert!(!error.contains(prompt), "{error}");

    let revoke = content_options(&["revoke", "--db", &db, "--source-id", "harness.pi"]);
    let mut revoked = Vec::new();
    execute_content(&revoke, &mut revoked).unwrap();
    assert_eq!(revoked, b"Content preview approval is revoked.\n");
    let revoke_kind = content_options(&[
        "revoke",
        "--db",
        &db,
        "--source-id",
        "harness.pi",
        "--kind",
        "pi.mcp_payload",
    ]);
    let mut revoked_kind = Vec::new();
    execute_content(&revoke_kind, &mut revoked_kind).unwrap();
    assert_eq!(
        revoked_kind,
        b"Pi MCP payload preview approval is revoked.\n"
    );
    let grants: i64 = rusqlite::Connection::open(&fixture.db)
        .unwrap()
        .query_row("SELECT COUNT(*) FROM agenturm_content_grants", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(grants, 0);
    let mut after_revoke = Vec::new();
    execute_content(&preview, &mut after_revoke).unwrap();
    assert_eq!(
        serde_json::from_slice::<String>(&after_revoke).unwrap(),
        prompt
    );

    // Privileged operation previews never fall through to the prompt route.
    let privileged = content_options(&[
        "preview",
        "--db",
        &db,
        "--source-id",
        "harness.pi",
        "--config",
        &config_arg,
        "--kind",
        "codex.mcp_payload",
        "--session-id",
        PI_SESSION,
        "--turn-id",
        PI_TURN,
        "--operation-id",
        "operation",
        "--event-id",
        &reference.event_id,
        "--revision",
        "0",
    ]);
    let mut private_output = Vec::new();
    let error = super::portable::execute(&privileged, &mut private_output).unwrap_err();
    assert!(private_output.is_empty());
    assert!(error.contains("Privileged content preview"), "{error}");
    assert!(!error.contains(prompt), "{error}");
}

#[test]
fn configured_generic_source_previews_binds_grants_and_revokes() {
    let root = std::env::temp_dir().join(format!(
        "agenturm-generic-content-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&root).unwrap();
    let root = fs::canonicalize(root).unwrap();
    let plugin_id = "fixture.v2-h01-sixth";
    let source_id = "harness.v2-h01-sixth";
    let session_id = "sixth-session-003";
    let sentinel = "SIXTH_PRIVATE_SENTINEL_4d2b";
    let prompt = format!("synthetic sixth private prompt {sentinel}\n");
    let source_root = root.join("sixth-source");
    fs::create_dir(&source_root).unwrap();
    fs::write(
        source_root.join("source.txt"),
        format!("{prompt}\u{0007}\u{202e}"),
    )
    .unwrap();
    let adapter = root.join("sixth_adapter.py");
    fs::write(&adapter, b"fixture adapter\n").unwrap();
    let artifact_sha256 = format!("{:x}", Sha256::digest(fs::read(&adapter).unwrap()));
    let catalog = root.join("catalog.json");
    fs::write(
        &catalog,
        serde_json::to_vec(&json!({
            "version": 1,
            "plugins": [{
                "plugin_id": plugin_id,
                "adapter": adapter,
                "sha256": artifact_sha256,
                "protocol": 1,
                "features": ["source-adapter/1", "configured-root/1"],
                "observation_format": "agenturm-observations/1",
            }],
        }))
        .unwrap(),
    )
    .unwrap();
    let config = root.join("config.json");
    fs::write(
        &config,
        serde_json::to_vec(&json!({
            "version": 2,
            "plugin_host": root.join("plugin-host"),
            "plugin_catalog": catalog,
            "sources": [{
                "plugin_id": plugin_id,
                "source_id": source_id,
                "source_root": source_root,
            }],
        }))
        .unwrap(),
    )
    .unwrap();
    let db = root.join("sixth-history.sqlite");
    let source = ExtensionId::parse(source_id).unwrap();
    let mut store = Store::open_collector(&db).unwrap();
    ObservationStore::commit(
        &mut store,
        source_id,
        None,
        "sixth-cursor-1",
        &[Observation {
            harness_id: source.clone(),
            event_id: "sixth-event-1".into(),
            revision: 0,
            identity: ObservationIdentity::session(session_id),
            observed_at_unix_ns: 1_795_190_000_000_000_000,
            kind: ObservationKind::Message {
                role: "user".into(),
            },
        }],
    )
    .unwrap();
    drop(store);

    let references = list_user_prompts(&db, &config, &source, session_id, None, None).unwrap();
    assert_eq!(references.len(), 1);
    assert_eq!(references[0].event_id, "sixth-event-1");
    assert_eq!(references[0].turn_id, "");
    assert!(
        !serde_json::to_string(&references)
            .unwrap()
            .contains(sentinel)
    );
    let reference = &references[0];
    let mut output = Vec::new();
    reveal_user_prompt(
        &db,
        &config,
        &source,
        PromptSelection {
            session_id,
            worker_id: None,
            event_id: &reference.event_id,
            revision: reference.revision,
            snapshot_id: reference.snapshot_id,
            history_identity: reference.history_identity.as_deref(),
        },
        &mut output,
        None,
    )
    .unwrap();
    assert_eq!(serde_json::from_slice::<String>(&output).unwrap(), prompt);

    let binding = ContentOptions {
        action: Action::Binding {
            config: config.clone(),
            kind: None,
        },
        db: db.clone(),
        source_id: source.clone(),
    };
    let mut output = Vec::new();
    operations::execute(&binding, &mut output).unwrap();
    let binding: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(binding["kind"], "generic.user_text");
    assert!(!String::from_utf8_lossy(&output).contains(sentinel));

    let grant = ContentOptions {
        action: Action::Grant {
            config: config.clone(),
            kind: None,
        },
        db: db.clone(),
        source_id: source.clone(),
    };
    let mut output = Vec::new();
    operations::execute(&grant, &mut output).unwrap();
    assert_eq!(
        String::from_utf8(output).unwrap(),
        "Approved Configured source user-text preview for this source.\n"
    );
    let scope = agenturm_content::bind_with_registry(
        &config.content_provider_registry(),
        &super::source_resolver(&config),
        &source,
        None,
    )
    .unwrap()
    .scope()
    .clone();
    let grant = Store::open_read_only(&db)
        .unwrap()
        .current_content_grant(&scope)
        .unwrap();
    assert!(grant.is_some());

    let revoke = ContentOptions {
        action: Action::Revoke { kind: None },
        db: db.clone(),
        source_id: source.clone(),
    };
    let mut output = Vec::new();
    operations::execute(&revoke, &mut output).unwrap();
    assert_eq!(
        String::from_utf8(output).unwrap(),
        "Content preview approval is revoked.\n"
    );
    let grant = Store::open_read_only(&db)
        .unwrap()
        .current_content_grant(&scope)
        .unwrap();
    assert!(grant.is_none());

    fs::remove_file(source_root.join("source.txt")).unwrap();
    let error = list_user_prompts(&db, &config, &source, session_id, None, None).unwrap_err();
    assert!(!error.contains(sentinel));
    fs::remove_dir_all(root).unwrap();
}
