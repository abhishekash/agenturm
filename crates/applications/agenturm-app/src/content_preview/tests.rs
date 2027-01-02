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
fn mixed_grants_between_sources_do_not_cross_authorize_selected_run() {
    let fixture = Fixture::new();
    let db = fixture.root.join("history.sqlite");
    let mut store = Store::open_collector(&db).unwrap();
    let selected = fixture.scope();
    store.grant_content(&selected).unwrap();
    let other_source_fingerprint = agenturm_store::ContentGrantScope::new(
        selected.source_id().clone(),
        selected.kind(),
        [9u8; 32],
    );
    assert!(
        store
            .current_content_grant(&other_source_fingerprint)
            .unwrap()
            .is_none(),
        "a grant for one source fingerprint must not authorize another source"
    );
    assert!(store.current_content_grant(&selected).unwrap().is_some());
    store
        .revoke_content(selected.source_id(), selected.kind())
        .unwrap();
    assert!(store.current_content_grant(&selected).unwrap().is_none());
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
fn prompt_page_cursor_window_mismatch_is_stale_and_foreign_pages_never_return_rows() {
    let mut fixture = PromptFixture::new(FixtureRoot::build().prompts_101());
    let _ = seed_101_prompts(&mut fixture);
    let anchor = agenturm_ui::WorkAnchor {
        source: "harness.pi".into(),
        session: PI_SESSION.into(),
        worker: None,
        turn: None,
    };
    let first = crate::cockpit_workflows::execute_prompt_with_config(
        &fixture.db,
        None,
        agenturm_ui::WorkCommand::Prompts(anchor.clone()),
        Some(&fixture),
    )
    .unwrap();
    let agenturm_ui::WorkResult::PromptHistory(first) = first else {
        panic!("prompt history page");
    };
    assert_eq!(
        first.availability,
        agenturm_ui::PromptAvailability::Available
    );
    assert_eq!(first.entries.len(), 100);
    let cursor = first.older.clone().expect("101st request cursor");
    let mut wrong_snapshot = cursor.clone();
    wrong_snapshot.snapshot_id = 999.into();
    let result = crate::cockpit_workflows::execute_prompt_with_config(
        &fixture.db,
        None,
        agenturm_ui::WorkCommand::PromptPage {
            anchor: anchor.clone(),
            before: Some(wrong_snapshot),
        },
        Some(&fixture),
    )
    .unwrap();
    let agenturm_ui::WorkResult::PromptHistory(stale) = result else {
        panic!("stale prompt page");
    };
    assert!(matches!(
        &stale.availability,
        agenturm_ui::PromptAvailability::Stale(reason) if reason.contains("window changed")
    ));
    assert!(stale.entries.is_empty());

    let mut wrong_history = cursor.clone();
    wrong_history.history_identity = "different-history".into();
    let result = crate::cockpit_workflows::execute_prompt_with_config(
        &fixture.db,
        None,
        agenturm_ui::WorkCommand::PromptPage {
            anchor: anchor.clone(),
            before: Some(wrong_history),
        },
        Some(&fixture),
    )
    .unwrap();
    let agenturm_ui::WorkResult::PromptHistory(stale) = result else {
        panic!("stale prompt page");
    };
    assert!(matches!(
        stale.availability,
        agenturm_ui::PromptAvailability::Stale(_)
    ));
    assert!(stale.entries.is_empty());

    let result = crate::cockpit_workflows::execute_prompt_with_config(
        &fixture.db,
        None,
        agenturm_ui::WorkCommand::PromptPage {
            anchor: anchor.clone(),
            before: Some(cursor.clone()),
        },
        Some(&fixture),
    )
    .unwrap();
    let agenturm_ui::WorkResult::PromptHistory(second) = result else {
        panic!("second prompt page");
    };
    assert_eq!(
        second.availability,
        agenturm_ui::PromptAvailability::Available
    );
    assert_eq!(second.entries.len(), 1);
    assert_eq!(second.entries[0].anchor.turn.as_deref(), Some("prompt-000"));
    assert!(
        second.entries.iter().all(|entry| first
            .entries
            .iter()
            .all(|row| row.event_id != entry.event_id)),
        "no request may repeat across pages"
    );
    assert!(second.older.is_none());

    // Replacing the pinned source invalidates an in-flight cursor page and
    // never returns a body or a foreign row.
    let path = fixture.root.source_root("pi");
    let bytes = fs::read(&path).unwrap();
    let replacement = path.with_extension("replacement");
    fs::write(&replacement, &bytes).unwrap();
    fs::rename(&replacement, &path).unwrap();
    let result = crate::cockpit_workflows::execute_prompt_with_config(
        &fixture.db,
        None,
        agenturm_ui::WorkCommand::PromptPage {
            anchor,
            before: Some(cursor),
        },
        Some(&fixture),
    )
    .unwrap();
    let agenturm_ui::WorkResult::PromptHistory(changed) = result else {
        panic!("changed prompt page");
    };
    assert!(
        matches!(
            changed.availability,
            agenturm_ui::PromptAvailability::Denied(_) | agenturm_ui::PromptAvailability::Stale(_)
        ),
        "{:?}",
        changed.availability
    );
    assert!(changed.entries.is_empty());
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

#[test]
fn cancelled_prompt_reads_never_write_or_paint_a_superseded_body() {
    let prompt = "CANCELLED_SENTINEL must stay private";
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
    let selection = || PromptSelection {
        session_id: PI_SESSION,
        worker_id: None,
        event_id: &reference.event_id,
        revision: reference.revision,
        snapshot_id: reference.snapshot_id,
        history_identity: reference.history_identity.as_deref(),
    };
    let cancelled = AtomicBool::new(true);
    let mut output = Vec::new();
    let error = reveal_user_prompt_cancellable(
        &fixture.db,
        &fixture,
        &source,
        selection(),
        &mut output,
        None,
        Some(&cancelled),
    )
    .unwrap_err();
    assert!(error.contains("cancelled"), "{error}");
    assert!(output.is_empty());
    let error = list_user_prompts_cancellable(
        &fixture.db,
        &fixture,
        &source,
        PI_SESSION,
        None,
        None,
        Some(&cancelled),
    )
    .unwrap_err();
    assert!(error.contains("cancelled"), "{error}");

    // A blocked source resolution observes the cancellation after it returns
    // and still emits no body bytes.
    struct BlockingSource {
        resolved: ResolvedSource,
        entered: std::sync::mpsc::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
    }
    impl ContentSourceConfig for BlockingSource {
        fn resolve_content_source(
            &self,
            id: &ExtensionId,
        ) -> Result<agenturm_content::ResolvedSource, String> {
            self.entered.send(()).unwrap();
            self.release
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            if id.as_str() != self.resolved.source_id {
                return Err("Source is not configured".into());
            }
            Ok(self.resolved.clone())
        }
    }
    let resolved = fixture.resolve_content_source(&source).unwrap();
    let (entered, waiting) = std::sync::mpsc::channel();
    let (release, blocked) = std::sync::mpsc::channel();
    let config = BlockingSource {
        resolved,
        entered,
        release: blocked,
    };
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let (result, output) = std::thread::scope(|scope| {
        let cancel_for_read = std::sync::Arc::clone(&cancel);
        let db = fixture.db.clone();
        let event_id = reference.event_id.clone();
        let snapshot_id = reference.snapshot_id;
        let history_identity = reference.history_identity.clone();
        let revision = reference.revision;
        let read = scope.spawn(move || {
            let mut output = Vec::new();
            let selection = PromptSelection {
                session_id: PI_SESSION,
                worker_id: None,
                event_id: &event_id,
                revision,
                snapshot_id,
                history_identity: history_identity.as_deref(),
            };
            let result = reveal_user_prompt_cancellable(
                &db,
                &config,
                &source,
                selection,
                &mut output,
                None,
                Some(&cancel_for_read),
            );
            (result, output)
        });
        waiting
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        // Back/leave responds before the blocked read returns: the caller can
        // cancel and continue while the resolver is still parked.
        cancel.store(true, Ordering::Release);
        release.send(()).unwrap();
        read.join().unwrap()
    });
    assert!(result.unwrap_err().contains("cancelled"));
    assert!(output.is_empty());
}

#[test]
fn temporary_preview_results_are_keyed_to_revision_scope_grant_and_generation() {
    let mut fixture = PromptFixture::new(FixtureRoot::build());
    let reference = seed_single_pi_prompt(
        &mut fixture,
        "harness.pi",
        PI_SESSION,
        None,
        PI_TURN,
        "A_BODY_SENTINEL",
    );
    let source = fixture.source("harness.pi");
    let selection = PromptSelection {
        session_id: PI_SESSION,
        worker_id: None,
        event_id: &reference.event_id,
        revision: reference.revision,
        snapshot_id: reference.snapshot_id,
        history_identity: reference.history_identity.as_deref(),
    };
    let identity_a = PreviewIdentity::of(&source, &selection);
    let mut results = PreviewResults::default();
    let generation = results.generation();
    let grant = [7u8; 32];
    assert_eq!(
        results.insert(identity_a.clone(), grant, "A_BODY_SENTINEL".into()),
        generation
    );
    assert_eq!(
        results.get(&identity_a, grant, generation),
        Some("A_BODY_SENTINEL")
    );
    // Wrong grant, generation, revision, snapshot or scope never returns it.
    assert!(results.get(&identity_a, [8u8; 32], generation).is_none());
    let stale_generation = PreviewGeneration(generation.0.wrapping_sub(1));
    assert!(results.get(&identity_a, grant, stale_generation).is_none());
    let mut wrong_revision = identity_a.clone();
    wrong_revision.revision = wrong_revision.revision.wrapping_add(1);
    assert!(results.get(&wrong_revision, grant, generation).is_none());
    let mut wrong_scope = identity_a.clone();
    wrong_scope.session = Some("other-session".into());
    assert!(results.get(&wrong_scope, grant, generation).is_none());
    let mut wrong_worker = identity_a.clone();
    wrong_worker.worker = Some("worker-b".into());
    assert!(results.get(&wrong_worker, grant, generation).is_none());
    let mut wrong_snapshot = identity_a.clone();
    wrong_snapshot.snapshot_id = Some(999.into());
    assert!(results.get(&wrong_snapshot, grant, generation).is_none());
    let mut wrong_history = identity_a.clone();
    wrong_history.history_identity = Some("other-history".into());
    assert!(results.get(&wrong_history, grant, generation).is_none());

    // A -> B -> A with revocation cannot paint the old A body.
    let mut selection_b = selection;
    selection_b.event_id = "pi:other:event:message";
    let identity_b = PreviewIdentity::of(&source, &selection_b);
    results.insert(identity_b.clone(), grant, "B_BODY".into());
    let revoked = results.revoke_source(&source);
    assert!(revoked.0 > generation.0);
    assert!(results.get(&identity_a, grant, generation).is_none());
    assert!(results.get(&identity_b, grant, generation).is_none());
    assert!(
        results
            .get(&identity_a, grant, results.generation())
            .is_none()
    );
    let newer = results.generation();
    results.insert(identity_a.clone(), grant, "A_REAUTHORIZED".into());
    assert_eq!(results.get(&identity_a, grant, generation), None);
    assert_eq!(results.get(&identity_a, grant, stale_generation), None);
    assert_eq!(
        results.get(&identity_a, grant, newer),
        Some("A_REAUTHORIZED")
    );
    assert_eq!(
        results.get(&identity_a, grant, revoked),
        Some("A_REAUTHORIZED")
    );
    let after_invalidate = results.invalidate();
    assert!(results.get(&identity_a, grant, newer).is_none());
    assert_eq!(results.generation(), after_invalidate);
}

const TIMING_PROMPTS: usize = 256;
const TIMING_UNRELATED_EVENTS: usize = 100_000;

struct TimingSamples(Vec<f64>);

impl TimingSamples {
    fn collect(mut sample: impl FnMut() -> f64) -> Self {
        Self((0..5).map(|_| sample()).collect())
    }

    fn median(&self) -> f64 {
        let mut values = self.0.clone();
        values.sort_by(f64::total_cmp);
        values[values.len() / 2]
    }

    fn range(&self) -> (f64, f64) {
        let min = self.0.iter().copied().fold(f64::INFINITY, f64::min);
        let max = self.0.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        (min, max)
    }

    fn report(&self, phase: &str, cold_ms: f64, source_bytes: usize) {
        let (min, max) = self.range();
        println!(
            "prompt_timing phase={phase} prompts={TIMING_PROMPTS} unrelated_events={TIMING_UNRELATED_EVENTS} source_bytes={source_bytes} cold_ms={cold_ms:.3} warm_samples={:?} warm_median_ms={:.3} warm_range_ms={:.3}..{:.3} sql_only={}",
            self.0
                .iter()
                .map(|value| (value * 1000.0).round() / 1000.0)
                .collect::<Vec<_>>(),
            self.median(),
            min,
            max,
            phase.starts_with("sql_"),
        );
    }
}

fn evict_clean_caches(paths: &[&Path]) {
    for path in paths {
        let Ok(file) = fs::File::open(path) else {
            continue;
        };
        use std::os::fd::AsRawFd;
        // SAFETY: the file descriptor is owned by `file` for this call.
        unsafe {
            libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED);
        }
    }
}

fn elapsed_ms(start: std::time::Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}

#[test]
#[ignore = "timing fixture: run with --ignored --nocapture"]
fn prompt_timing_archive_has_cold_and_five_warm_phase_samples() {
    use agenturm_kernel::ObservationStore;

    let mut fixture = PromptFixture::new(FixtureRoot::build());
    fixture.add_provider("pi");
    let path = fixture.root.source_root("pi");
    let turn_ids = (0..TIMING_PROMPTS)
        .map(|index| format!("timing-{index:03}"))
        .collect::<Vec<_>>();
    let timestamps = (0..TIMING_PROMPTS)
        .map(|index| format!("2026-11-20T12:{:02}:{:02}Z", index / 60, index % 60))
        .collect::<Vec<_>>();
    let bodies = (0..TIMING_PROMPTS)
        .map(|index| {
            format!(
                "synthetic timing request {index:03} with a line of prose that is long enough to wrap in the reader at eighty columns without printing this body anywhere"
            )
        })
        .collect::<Vec<_>>();
    let rows = (0..TIMING_PROMPTS)
        .map(|index| {
            (
                turn_ids[index].as_str(),
                timestamps[index].as_str(),
                bodies[index].as_str(),
            )
        })
        .collect::<Vec<_>>();
    let (cursor, prompts) = write_pi_transcript(&fixture, &path, "timing-session", None, &rows);
    {
        let mut store = fixture.open_store();
        commit_pi_prompts(
            &mut store,
            "harness.pi",
            "timing-session",
            None,
            &cursor,
            &prompts,
        );
        let noise_source = "harness.timing-noise";
        let mut previous: Option<String> = None;
        let mut batch = 0usize;
        while batch * 2_000 < TIMING_UNRELATED_EVENTS {
            let start = batch * 2_000;
            let end = (start + 2_000).min(TIMING_UNRELATED_EVENTS);
            let observations = (start..end)
                .map(|index| Observation {
                    harness_id: ExtensionId::parse(noise_source).unwrap(),
                    event_id: format!("noise-event-{index:06}"),
                    revision: 0,
                    identity: ObservationIdentity::session("noise-session"),
                    observed_at_unix_ns: u64::try_from(index).unwrap() + 1,
                    kind: ObservationKind::Message {
                        role: "assistant".into(),
                    },
                })
                .collect::<Vec<_>>();
            let next = format!("timing-noise-cursor-{batch}");
            ObservationStore::commit(
                &mut store,
                noise_source,
                previous.as_deref(),
                &next,
                &observations,
            )
            .unwrap();
            previous = Some(next);
            batch += 1;
        }
    }
    let source_bytes = usize::try_from(fs::metadata(&path).unwrap().len()).unwrap();
    let db = fixture.db.clone();
    let wal = db.with_extension("sqlite-wal");
    let shm = db.with_extension("sqlite-shm");
    let cache_paths = [db.as_path(), wal.as_path(), shm.as_path(), path.as_path()];
    let source = fixture.source("harness.pi");
    let scope = agenturm_content::bind(&super::source_resolver(&fixture), &source, None)
        .unwrap()
        .scope()
        .clone();
    let references =
        list_user_prompts(&db, &fixture, &source, "timing-session", None, None).unwrap();
    assert_eq!(references.len(), TIMING_PROMPTS);
    let target = references.last().unwrap().clone();

    // SQL-only index window.
    evict_clean_caches(&cache_paths);
    let cold_store = Store::open_read_only(&db).unwrap();
    let start = std::time::Instant::now();
    let indexed = cold_store
        .current_user_text_references(&scope, "timing-session", None)
        .unwrap();
    let cold_sql = elapsed_ms(start);
    assert_eq!(indexed.len(), TIMING_PROMPTS);
    let sql_samples = TimingSamples::collect(|| {
        let start = std::time::Instant::now();
        let rows = cold_store
            .current_user_text_references(&scope, "timing-session", None)
            .unwrap();
        assert_eq!(rows.len(), TIMING_PROMPTS);
        elapsed_ms(start)
    });
    sql_samples.report("sql_index", cold_sql, source_bytes);

    // SQL-only exact-row evidence lookup.
    let cold_reader = Store::open_read_only(&db).unwrap();
    let start = std::time::Instant::now();
    let exact = cold_reader
        .with_local_prompt_snapshot(|store| {
            store.current_user_text_evidence(&scope, &target.event_id, target.revision, None)
        })
        .unwrap()
        .unwrap()
        .unwrap();
    let cold_exact = elapsed_ms(start);
    assert_eq!(exact.session_id, "timing-session");
    let exact_samples = TimingSamples::collect(|| {
        let start = std::time::Instant::now();
        let evidence = cold_reader
            .with_local_prompt_snapshot(|store| {
                store.current_user_text_evidence(&scope, &target.event_id, target.revision, None)
            })
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(evidence.revision, target.revision);
        elapsed_ms(start)
    });
    exact_samples.report("sql_exact", cold_exact, source_bytes);

    // Source bytes read + SHA-256 floor (verification lower bound).
    evict_clean_caches(&cache_paths);
    let start = std::time::Instant::now();
    let bytes = fs::read(&path).unwrap();
    let digest = Sha256::digest(&bytes);
    let cold_source = elapsed_ms(start);
    assert_eq!(digest.len(), 32);
    let source_samples = TimingSamples::collect(|| {
        let start = std::time::Instant::now();
        let bytes = fs::read(&path).unwrap();
        let digest = Sha256::digest(&bytes);
        assert_eq!(digest.len(), 32);
        elapsed_ms(start)
    });
    source_samples.report("source_read_hash_floor", cold_source, source_bytes);

    // Full listing path: SQL + source verification + extraction of all rows.
    evict_clean_caches(&cache_paths);
    let cold_list_store = Store::open_read_only(&db).unwrap();
    let start = std::time::Instant::now();
    let listed = list_user_prompts(
        &db,
        &fixture,
        &source,
        "timing-session",
        None,
        Some(&cold_list_store),
    )
    .unwrap();
    let cold_list = elapsed_ms(start);
    assert_eq!(listed.len(), TIMING_PROMPTS);
    let list_samples = TimingSamples::collect(|| {
        let start = std::time::Instant::now();
        let listed = list_user_prompts(
            &db,
            &fixture,
            &source,
            "timing-session",
            None,
            Some(&cold_list_store),
        )
        .unwrap();
        assert_eq!(listed.len(), TIMING_PROMPTS);
        elapsed_ms(start)
    });
    list_samples.report("list_verify_extract_256", cold_list, source_bytes);

    // Exact body path: SQL evidence + source verification + extraction +
    // JSON encode into a sink (no body captured or logged).
    evict_clean_caches(&cache_paths);
    let cold_body_store = Store::open_read_only(&db).unwrap();
    let selection = || PromptSelection {
        session_id: "timing-session",
        worker_id: None,
        event_id: &target.event_id,
        revision: target.revision,
        snapshot_id: target.snapshot_id,
        history_identity: target.history_identity.as_deref(),
    };
    let start = std::time::Instant::now();
    reveal_user_prompt(
        &db,
        &fixture,
        &source,
        selection(),
        &mut std::io::sink(),
        Some(&cold_body_store),
    )
    .unwrap();
    let cold_body = elapsed_ms(start);
    let body_samples = TimingSamples::collect(|| {
        let start = std::time::Instant::now();
        reveal_user_prompt(
            &db,
            &fixture,
            &source,
            selection(),
            &mut std::io::sink(),
            Some(&cold_body_store),
        )
        .unwrap();
        elapsed_ms(start)
    });
    body_samples.report("body_verify_extract", cold_body, source_bytes);
}

mod conversation_ux33_tests {
    use super::*;
    use agenturm_content::{
        AssistantReplyFinality, AssistantReplySelection, AssistantTextProvider,
        ContentProviderContract, ContentProviderDescriptor, ContentProviderRegistry,
        ProvenAssistantReply, ResolvedSource,
    };
    use agenturm_kernel::{Observation, ObservationIdentity, ObservationKind, ObservationStore};
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    const SOURCE_ID: &str = "harness.ux33.conversation";
    const PLUGIN_ID: &str = "fixture.ux33.conversation";
    const SESSION_ID: &str = "conversation-session";
    const TURN_ID: &str = "conversation-turn";
    const REQUEST_SENTINEL: &str = "CONVERSATION_REQUEST_SENTINEL_4a9c";
    const REPLY_SENTINEL: &str = "CONVERSATION_REPLY_SENTINEL_7b2d";
    const CURSOR: &str = "v2:1:2:3:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc:opaque";

    fn sidecar_path(source_path: &Path) -> PathBuf {
        source_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("assistant-fixture.json")
    }

    struct SyntheticConversationProvider {
        proofs: Arc<AtomicUsize>,
    }

    impl AssistantTextProvider for SyntheticConversationProvider {
        fn prove_reply(
            &self,
            source_path: &Path,
            selection: &AssistantReplySelection<'_>,
            cancel: Option<&AtomicBool>,
        ) -> Result<ProvenAssistantReply, String> {
            self.proofs.fetch_add(1, Ordering::SeqCst);
            if cancel.is_some_and(|cancel| cancel.load(Ordering::Acquire)) {
                return Err("Assistant reply read cancelled".into());
            }
            let bytes =
                fs::read(sidecar_path(source_path)).map_err(|_| "source unavailable".to_owned())?;
            let document: Value =
                serde_json::from_slice(&bytes).map_err(|_| "source is invalid".to_owned())?;
            if document.get("cursor").and_then(Value::as_str) != Some(selection.cursor) {
                return Err("source changed".into());
            }
            let row = document
                .get("messages")
                .and_then(Value::as_array)
                .and_then(|rows| {
                    rows.iter().find(|row| {
                        row.get("event_id").and_then(Value::as_str) == Some(selection.event_id)
                    })
                })
                .ok_or_else(|| "reply missing".to_owned())?;
            if row.get("turn_id").and_then(Value::as_str) != Some(selection.turn_id)
                || row.get("revision").and_then(Value::as_u64)
                    != Some(u64::from(selection.revision))
                || row.get("observed_at_unix_ns").and_then(Value::as_u64)
                    != Some(selection.observed_at_unix_ns)
            {
                return Err("reply identity mismatch".into());
            }
            if row.get("progress").and_then(Value::as_bool) == Some(true) {
                return Err(
                    "The selected assistant reply has no provable visible final text".into(),
                );
            }
            let text = row
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| "reply text missing".to_owned())?
                .to_owned();
            let finality = if row.get("complete").and_then(Value::as_bool) == Some(true) {
                AssistantReplyFinality::Complete
            } else {
                AssistantReplyFinality::Latest
            };
            Ok(ProvenAssistantReply {
                text,
                event_id: selection.event_id.to_owned(),
                turn_id: selection.turn_id.to_owned(),
                revision: selection.revision,
                observed_at_unix_ns: selection.observed_at_unix_ns,
                finality,
                source_binding: format!("{:x}", Sha256::digest(&bytes)),
            })
        }

        fn verify_source(&self, source_path: &Path, source_binding: &str) -> Result<(), String> {
            let bytes =
                fs::read(sidecar_path(source_path)).map_err(|_| "source unavailable".to_owned())?;
            if format!("{:x}", Sha256::digest(&bytes)) != source_binding {
                return Err("source binding changed".into());
            }
            Ok(())
        }
    }

    struct ConversationFixture {
        root: PathBuf,
        source_root: PathBuf,
        prompt_path: PathBuf,
        sidecar_path: PathBuf,
        db: PathBuf,
        source_id: ExtensionId,
        plugin_id: ExtensionId,
        registry: ContentProviderRegistry,
        store: Store,
        reply_proofs: Arc<AtomicUsize>,
    }

    impl ConversationFixture {
        fn new(label: &str, prompt: &str, reply: &str, complete: bool) -> Self {
            Self::new_with_contract(
                label,
                prompt,
                reply,
                complete,
                ContentProviderContract::Generic,
            )
        }

        fn new_with_contract(
            label: &str,
            prompt: &str,
            reply: &str,
            complete: bool,
            contract: ContentProviderContract,
        ) -> Self {
            let root = std::env::temp_dir().join(format!(
                "agenturm-ux33-conversation-{label}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir(&root).unwrap();
            let root = fs::canonicalize(root).unwrap();
            let source_root = root.join("source");
            fs::create_dir(&source_root).unwrap();
            let prompt_path = source_root.join("source.txt");
            fs::write(&prompt_path, prompt).unwrap();
            let sidecar_path = sidecar_path(&prompt_path);
            fs::write(
                &sidecar_path,
                serde_json::to_vec(&json!({
                    "cursor": CURSOR,
                    "messages": [{
                        "event_id": "conversation:assistant-1",
                        "turn_id": TURN_ID,
                        "revision": 0,
                        "observed_at_unix_ns": 200u64,
                        "text": reply,
                        "complete": complete,
                    }],
                }))
                .unwrap(),
            )
            .unwrap();
            let source_id = ExtensionId::parse(SOURCE_ID).unwrap();
            let plugin_id = ExtensionId::parse(PLUGIN_ID).unwrap();
            let reply_proofs = Arc::new(AtomicUsize::new(0));
            let mut registry = ContentProviderRegistry::new();
            registry
                .register(
                    ContentProviderDescriptor::new(plugin_id.clone(), contract)
                        .with_assistant_text(Arc::new(SyntheticConversationProvider {
                            proofs: Arc::clone(&reply_proofs),
                        })),
                )
                .unwrap();
            let db = root.join("history.sqlite");
            let mut store = Store::open_collector(&db).unwrap();
            let mut user_identity = ObservationIdentity::session(SESSION_ID);
            user_identity.turn_id = Some(TURN_ID.into());
            let mut assistant_identity = ObservationIdentity::session(SESSION_ID);
            assistant_identity.turn_id = Some(TURN_ID.into());
            ObservationStore::commit(
                &mut store,
                SOURCE_ID,
                None,
                CURSOR,
                &[
                    Observation {
                        harness_id: source_id.clone(),
                        event_id: "conversation:user-1".into(),
                        revision: 0,
                        identity: user_identity,
                        observed_at_unix_ns: 100,
                        kind: ObservationKind::Message {
                            role: "user".into(),
                        },
                    },
                    Observation {
                        harness_id: source_id.clone(),
                        event_id: "conversation:assistant-1".into(),
                        revision: 0,
                        identity: assistant_identity,
                        observed_at_unix_ns: 200,
                        kind: ObservationKind::Message {
                            role: "assistant".into(),
                        },
                    },
                ],
            )
            .unwrap();
            drop(store);
            // Prompt-lane writers are read-only or absent; writes open their
            // own collector lease below so tests match that production shape.
            let store = Store::open_read_only(&db).unwrap();
            Self {
                root,
                source_root,
                prompt_path,
                sidecar_path,
                db,
                source_id,
                plugin_id,
                registry,
                store,
                reply_proofs,
            }
        }

        fn reply_proofs(&self) -> usize {
            self.reply_proofs.load(Ordering::SeqCst)
        }

        fn write_store(&self) -> Store {
            Store::open_collector(&self.db).unwrap()
        }

        fn grant_content(&self, scope: &agenturm_store::ContentGrantScope) {
            self.write_store().grant_content(scope).unwrap();
        }

        fn revoke_content(&self, source_id: &ExtensionId, kind: agenturm_store::ContentKind) {
            self.write_store().revoke_content(source_id, kind).unwrap();
        }

        fn scope(&self) -> conversation::ConversationScope {
            conversation::ConversationScope {
                source_id: self.source_id.clone(),
                session_id: SESSION_ID.into(),
                worker_id: None,
                turn_id: None,
            }
        }

        fn snapshot_and_history(&self) -> (ReadSnapshot, String) {
            let references = list_user_prompts(
                &self.db,
                self,
                &self.source_id,
                SESSION_ID,
                None,
                Some(&self.store),
            )
            .unwrap();
            let reference = references.first().unwrap();
            (reference.snapshot_id.unwrap(), store_history(&self.store))
        }

        fn assistant_grant(&self) -> agenturm_store::ContentGrantScope {
            agenturm_content::bind_assistant_with_registry(
                &self.registry,
                &super::source_resolver(self),
                &self.source_id,
            )
            .unwrap()
            .scope()
            .clone()
        }

        fn grant_scope(&mut self) -> agenturm_store::ContentGrantScope {
            let scope = self.assistant_grant();
            self.grant_content(&scope);
            scope
        }

        fn overview(
            &mut self,
            snapshot: ReadSnapshot,
            history: &str,
        ) -> Result<ConversationOverview, String> {
            let scope = self.scope();
            load_conversation_overview(&self.db, self, scope, snapshot, Some(history), None, None)
        }
    }

    impl ContentSourceConfig for ConversationFixture {
        fn resolve_content_source(&self, id: &ExtensionId) -> Result<ResolvedSource, String> {
            if id != &self.source_id {
                return Err("Source is not configured".into());
            }
            Ok(ResolvedSource {
                source_id: self.source_id.as_str().into(),
                plugin_id: self.plugin_id.as_str().into(),
                plugin_host: self.root.join("plugin-host"),
                adapter: self.root.join("adapter"),
                artifact_sha256: Some("a".repeat(64)),
                features: Some(vec!["source-adapter/1".into(), "configured-root/1".into()]),
                source_root: self.source_root.clone(),
            })
        }

        fn content_provider_registry(&self) -> ContentProviderRegistry {
            self.registry.clone()
        }
    }

    impl Drop for ConversationFixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn store_history(store: &Store) -> String {
        store.history_identity().unwrap()
    }

    fn overview_debug(overview: &ConversationOverview) -> String {
        format!(
            "{:?} {:?} {:?} {:?} {:?}",
            overview.access,
            overview.request_failure,
            overview.latest_instruction_failure,
            overview.pending_question_failure,
            overview.reply_failure
        )
    }

    #[test]
    fn conversation_permissions_states_and_transient_stale_delivery() {
        let mut fixture =
            ConversationFixture::new("stale", REQUEST_SENTINEL, REPLY_SENTINEL, false);
        let (snapshot, history) = fixture.snapshot_and_history();
        let scope = fixture.assistant_grant();
        let source = fixture.source_id.clone();

        // Prompt-only: request excerpt works while assistant reply is denied.
        let permissions = resolve_conversation_permissions(&fixture.store, &fixture, &source);
        assert_eq!(permissions.request, ConversationPermission::Granted);
        assert!(matches!(
            permissions.reply,
            ConversationPermission::ApprovalRequired(_)
        ));
        let prompt_only = fixture.overview(snapshot, &history).unwrap();
        assert_eq!(
            prompt_only
                .request
                .as_ref()
                .map(|excerpt| excerpt.text.as_str()),
            Some(REQUEST_SENTINEL)
        );
        assert!(prompt_only.reply.is_none());
        assert!(matches!(
            prompt_only.reply_failure,
            Some(ConversationPartFailure::PermissionRequired(_))
        ));
        assert!(!format!("{:?}", prompt_only.reply_failure).contains(REPLY_SENTINEL));

        // Grant the separate assistant scope: both excerpts become available
        // and the reply finality is Latest when completion is unknown.
        fixture.grant_content(&scope);
        let both = fixture.overview(snapshot, &history).unwrap();
        assert_eq!(both.request.as_ref().unwrap().text, REQUEST_SENTINEL);
        assert_eq!(both.reply.as_ref().unwrap().text, REPLY_SENTINEL);
        assert_eq!(
            both.reply_finality,
            Some(conversation::ReplyFinality::Latest)
        );
        let reply_excerpt = both.reply.as_ref().unwrap();
        let identity = both.reply_identity.clone().unwrap();
        let grant_binding = reply_excerpt.grant_binding.unwrap();
        assert_eq!(identity.kind, PreviewKind::AssistantReply);
        assert_eq!(identity.turn_id.as_deref(), Some(TURN_ID));
        let mut results = PreviewResults::default();
        let receipt = results.publish(identity.clone(), grant_binding, reply_excerpt.text.clone());
        assert_eq!(results.resolve(&receipt), Some(REPLY_SENTINEL));

        // Selection and generation changes drop the old body, including A -> B
        // -> A with the same identities.
        let mut wrong_selection = identity.clone();
        wrong_selection.event_id = "conversation:other".into();
        assert!(
            results
                .get(&wrong_selection, grant_binding, receipt.generation)
                .is_none()
        );
        let older_generation = receipt.generation;
        let invalidated = results.invalidate();
        assert_ne!(invalidated, older_generation);
        assert!(results.resolve(&receipt).is_none());
        let again = fixture.overview(snapshot, &history).unwrap();
        let receipt_a = results.publish(
            again.reply_identity.clone().unwrap(),
            again.reply.as_ref().unwrap().grant_binding.unwrap(),
            again.reply.as_ref().unwrap().text.clone(),
        );
        assert!(results.resolve(&receipt).is_none());
        assert_eq!(results.resolve(&receipt_a), Some(REPLY_SENTINEL));

        // Revocation clears transient reply content while prompt access stays
        // available; a later re-approval is a fresh grant binding/epoch.
        fixture.revoke_content(&source, agenturm_store::ContentKind::OpenCodeAssistantText);
        let revoked_permissions =
            resolve_conversation_permissions(&fixture.store, &fixture, &source);
        assert_eq!(revoked_permissions.request, ConversationPermission::Granted);
        assert!(matches!(
            revoked_permissions.reply,
            ConversationPermission::ApprovalRequired(_)
        ));
        results.revoke_source(&source);
        assert!(results.resolve(&receipt_a).is_none());
        let revoked = fixture.overview(snapshot, &history).unwrap();
        assert_eq!(revoked.request.as_ref().unwrap().text, REQUEST_SENTINEL);
        assert!(revoked.reply.is_none());
        assert!(matches!(
            revoked.reply_failure,
            Some(ConversationPartFailure::PermissionRequired(_))
        ));
        let revoked_scope = fixture.grant_scope();
        assert_eq!(
            revoked_scope.source_fingerprint(),
            scope.source_fingerprint()
        );
        let regranted = fixture.overview(snapshot, &history).unwrap();
        let new_binding = regranted.reply.as_ref().unwrap().grant_binding.unwrap();
        assert_ne!(
            new_binding, grant_binding,
            "re-approval changes grant epoch"
        );

        // Snapshot changes and source replacement never disclose a body.
        let wrong_snapshot: ReadSnapshot = 999u64.into();
        let stale = fixture.overview(wrong_snapshot, &history).unwrap();
        assert!(stale.stale.is_some());
        assert!(stale.request.is_none() && stale.reply.is_none());
        assert!(matches!(
            stale.reply_failure,
            Some(ConversationPartFailure::Stale(_))
        ));
        let changed = json!({
            "cursor": format!("{CURSOR}-changed"),
            "messages": [{
                "event_id": "conversation:assistant-1",
                "turn_id": TURN_ID,
                "revision": 0,
                "observed_at_unix_ns": 200u64,
                "text": "CONVERSATION_CHANGED_REPLY_2c8f",
                "complete": true,
            }],
        });
        fs::write(&fixture.sidecar_path, serde_json::to_vec(&changed).unwrap()).unwrap();
        let replaced = fixture.overview(snapshot, &history).unwrap();
        assert!(replaced.reply.is_none());
        assert!(matches!(
            replaced.reply_failure,
            Some(ConversationPartFailure::Stale(_))
        ));
        let debug = format!(
            "{:?} {:?} {:?}",
            replaced.reply_failure, replaced.notice, replaced.stale
        );
        assert!(!debug.contains(REPLY_SENTINEL), "{debug}");
        assert!(
            !debug.contains("CONVERSATION_CHANGED_REPLY_2c8f"),
            "{debug}"
        );
        results.revoke_source(&source);
        assert!(results.resolve(&receipt_a).is_none());

        // An explicit assistant read is usable independently from the prompt
        // path (reply-only) and honors cancellation.
        let assistant_refs = list_assistant_references_cancellable(
            &fixture.db,
            &fixture,
            &source,
            SESSION_ID,
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(assistant_refs.len(), 1);
        assert!(
            !serde_json::to_string(&assistant_refs)
                .unwrap()
                .contains(REPLY_SENTINEL)
        );
        let reference = &assistant_refs[0];
        let reply_only = read_assistant_reply_excerpt_cancellable(
            &fixture.db,
            &fixture,
            &source,
            AssistantSelection {
                session_id: SESSION_ID,
                worker_id: None,
                turn_id: &reference.turn_id,
                event_id: &reference.event_id,
                revision: reference.revision,
                snapshot_id: reference.snapshot_id,
                history_identity: reference.history_identity.as_deref(),
            },
            None,
            None,
        );
        // The sidecar was changed above and the source grant is current; the
        // stale proof fails without body disclosure.
        let error = reply_only.err().unwrap();
        assert!(!error.contains(REPLY_SENTINEL), "{error}");
        assert!(
            !error.contains("CONVERSATION_CHANGED_REPLY_2c8f"),
            "{error}"
        );
        let changed = json!({
            "cursor": CURSOR,
            "messages": [{
                "event_id": "conversation:assistant-1",
                "turn_id": TURN_ID,
                "revision": 0,
                "observed_at_unix_ns": 200u64,
                "text": REPLY_SENTINEL,
                "complete": true,
            }],
        });
        fs::write(&fixture.sidecar_path, serde_json::to_vec(&changed).unwrap()).unwrap();
        let reply_only = read_assistant_reply_excerpt_cancellable(
            &fixture.db,
            &fixture,
            &source,
            AssistantSelection {
                session_id: SESSION_ID,
                worker_id: None,
                turn_id: &reference.turn_id,
                event_id: &reference.event_id,
                revision: reference.revision,
                snapshot_id: reference.snapshot_id,
                history_identity: reference.history_identity.as_deref(),
            },
            None,
            None,
        )
        .unwrap();
        assert_eq!(reply_only.text, REPLY_SENTINEL);
        assert_eq!(reply_only.finality, conversation::ReplyFinality::Complete);
        assert!(!format!("{reply_only:?}").contains(REPLY_SENTINEL));
        let cancelled = AtomicBool::new(true);
        let error = read_assistant_reply_excerpt_cancellable(
            &fixture.db,
            &fixture,
            &source,
            AssistantSelection {
                session_id: SESSION_ID,
                worker_id: None,
                turn_id: &reference.turn_id,
                event_id: &reference.event_id,
                revision: reference.revision,
                snapshot_id: reference.snapshot_id,
                history_identity: reference.history_identity.as_deref(),
            },
            None,
            Some(&cancelled),
        )
        .err()
        .unwrap();
        assert!(error.contains("cancelled"), "{error}");
        assert!(!error.contains(REPLY_SENTINEL), "{error}");
        let _ = fixture.prompt_path;
        let _: Option<ContentProviderDescriptor> = None;
    }

    #[test]
    fn assistant_cli_kind_parses_for_grant_and_revoke() {
        let grant = content_options(&[
            "grant",
            "--db",
            "history.sqlite",
            "--source-id",
            SOURCE_ID,
            "--config",
            "sources.json",
            "--kind",
            "opencode.assistant_text",
        ]);
        assert!(matches!(
            grant.action,
            Action::Grant {
                kind: Some(ContentOperationKind::Assistant),
                ..
            }
        ));
        let revoke = content_options(&[
            "revoke",
            "--kind",
            "opencode.assistant_text",
            "--source-id",
            SOURCE_ID,
            "--config",
            "sources.json",
            "--db",
            "history.sqlite",
        ]);
        assert!(matches!(
            revoke.action,
            Action::Revoke {
                kind: Some(ContentOperationKind::Assistant)
            }
        ));
        // The revoke hint format is runnable with the documented --config flag.
        let parsed_hint = content_options(&[
            "revoke",
            "--kind",
            "opencode.assistant_text",
            "--source-id",
            SOURCE_ID,
            "--config",
            "<sources.json>",
            "--db",
            "<history.sqlite>",
        ]);
        assert!(matches!(
            parsed_hint.action,
            Action::Revoke {
                kind: Some(ContentOperationKind::Assistant)
            }
        ));
        assert_eq!(
            revoke_kind(ContentOperationKind::Assistant),
            agenturm_store::ContentKind::OpenCodeAssistantText
        );
        let preview = parse(
            &[
                "preview",
                "--db",
                "history.sqlite",
                "--source-id",
                SOURCE_ID,
                "--config",
                "sources.json",
                "--kind",
                "opencode.assistant_text",
                "--session-id",
                SESSION_ID,
                "--turn-id",
                TURN_ID,
                "--operation-id",
                "operation",
                "--event-id",
                "event",
                "--revision",
                "0",
            ]
            .iter()
            .map(|value| (*value).to_owned())
            .collect::<Vec<_>>(),
        );
        assert!(preview.is_err());
    }
    #[test]
    fn assistant_access_is_scoped_live_and_revocable_without_inferring_from_prompts() {
        let mut fixture =
            ConversationFixture::new("access", REQUEST_SENTINEL, REPLY_SENTINEL, true);
        let (snapshot, history) = fixture.snapshot_and_history();
        let source = fixture.source_id.clone();

        // Without an assistant grant the prompt is visible, the answer is
        // permission-required and the exact source scope is still described.
        let overview = fixture.overview(snapshot, &history).unwrap();
        assert_eq!(overview.request.as_ref().unwrap().text, REQUEST_SENTINEL);
        assert!(overview.reply.is_none());
        assert!(matches!(
            overview.reply_failure,
            Some(ConversationPartFailure::PermissionRequired(_))
        ));
        let access = &overview.access;
        assert_eq!(access.content_kind, "opencode.assistant_text");
        assert_eq!(access.source_label, "Configured source");
        assert!(access.can_grant && !access.granted);
        for required in [
            "visible agent answer text",
            "this exact local source only",
            "Prompts remain separate",
            "no reasoning or tool output",
            "read-only local source",
        ] {
            assert!(access.permits.contains(required), "{}", access.permits);
        }
        assert!(
            access.revoke_hint.contains(
                "agenturm content revoke --kind opencode.assistant_text --source-id harness.ux33.conversation"
            ),
            "{}",
            access.revoke_hint
        );
        assert!(access.revoke_hint.contains("--config <sources.json>"));
        let tokens = access
            .revoke_hint
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        assert_eq!(tokens[0], "agenturm");
        assert_eq!(tokens[1], "content");
        let parsed = parse(&tokens[2..]).expect("revoke hint must be a runnable command");
        assert!(matches!(
            parsed.action,
            Action::Revoke {
                kind: Some(ContentOperationKind::Assistant)
            }
        ));
        assert_eq!(parsed.source_id, source);
        let debug = overview_debug(&overview);
        assert!(!debug.contains(REPLY_SENTINEL), "{debug}");

        // Explicit approval updates the same scope; prompt access was never
        // consulted to infer it.
        set_assistant_reply_grant(&fixture.db, &fixture, SOURCE_ID, true, Some(&fixture.store))
            .unwrap();
        let granted = fixture.overview(snapshot, &history).unwrap();
        assert_eq!(granted.permissions.reply, ConversationPermission::Granted);
        assert!(granted.access.granted && !granted.access.can_grant);
        assert_eq!(granted.access.content_kind, access.content_kind);
        assert_eq!(granted.access.source_label, access.source_label);
        assert_eq!(granted.access.revoke_hint, access.revoke_hint);
        assert_eq!(granted.reply.as_ref().unwrap().text, REPLY_SENTINEL);

        // An independent process revocation is visible on the next fresh page
        // and a direct fresh read is approval-required with no body.
        fixture.revoke_content(&source, agenturm_store::ContentKind::OpenCodeAssistantText);
        let externally_revoked = fixture.overview(snapshot, &history).unwrap();
        assert!(externally_revoked.access.can_grant && !externally_revoked.access.granted);
        assert!(externally_revoked.reply.is_none());
        assert!(matches!(
            externally_revoked.reply_failure,
            Some(ConversationPartFailure::PermissionRequired(_))
        ));
        assert!(!overview_debug(&externally_revoked).contains(REPLY_SENTINEL));
        let reference = &list_assistant_references_cancellable(
            &fixture.db,
            &fixture,
            &source,
            SESSION_ID,
            None,
            None,
            None,
        )
        .unwrap()[0];
        let selection = || AssistantSelection {
            session_id: SESSION_ID,
            worker_id: None,
            turn_id: &reference.turn_id,
            event_id: &reference.event_id,
            revision: reference.revision,
            snapshot_id: reference.snapshot_id,
            history_identity: reference.history_identity.as_deref(),
        };
        let denied = read_assistant_reply_excerpt_cancellable(
            &fixture.db,
            &fixture,
            &source,
            selection(),
            None,
            None,
        )
        .expect_err("revoked assistant read must fail");
        assert!(
            agenturm_content::requires_content_approval(&denied),
            "fresh denied read must be classified as permission-required: {denied}"
        );
        assert!(!denied.contains(REPLY_SENTINEL), "{denied}");

        // Re-approval and explicit function revocation round-trip through the
        // durable store and keep the fresh granted flag truthful.
        set_assistant_reply_grant(&fixture.db, &fixture, SOURCE_ID, true, None).unwrap();
        let regranted = fixture.overview(snapshot, &history).unwrap();
        assert!(regranted.access.granted && !regranted.access.can_grant);
        assert_eq!(regranted.reply.as_ref().unwrap().text, REPLY_SENTINEL);
        set_assistant_reply_grant(&fixture.db, &fixture, SOURCE_ID, false, None).unwrap();
        let revoked = fixture.overview(snapshot, &history).unwrap();
        assert!(revoked.access.can_grant && !revoked.access.granted);
        assert!(revoked.reply.is_none());
        assert!(matches!(
            revoked.reply_failure,
            Some(ConversationPartFailure::PermissionRequired(_))
        ));
        assert!(!overview_debug(&revoked).contains(REPLY_SENTINEL));

        // The stale path still carries fresh access state and never a body.
        set_assistant_reply_grant(&fixture.db, &fixture, SOURCE_ID, true, None).unwrap();
        let wrong_snapshot: ReadSnapshot = 999u64.into();
        let stale = fixture.overview(wrong_snapshot, &history).unwrap();
        assert!(stale.stale.is_some());
        assert!(stale.access.granted && !stale.access.can_grant);
        assert!(stale.reply.is_none());
        assert!(matches!(
            stale.reply_failure,
            Some(ConversationPartFailure::Stale(_))
        ));
        assert!(!overview_debug(&stale).contains(REPLY_SENTINEL));
        fixture.revoke_content(&source, agenturm_store::ContentKind::OpenCodeAssistantText);
        let stale_revoked = fixture.overview(wrong_snapshot, &history).unwrap();
        assert!(stale_revoked.access.can_grant && !stale_revoked.access.granted);
        assert!(!overview_debug(&stale_revoked).contains(REPLY_SENTINEL));
    }

    #[test]
    fn set_assistant_reply_grant_rejects_invalid_unsupported_and_unconfigured_sources() {
        let fixture =
            ConversationFixture::new("access-errors", REQUEST_SENTINEL, REPLY_SENTINEL, true);
        let invalid = set_assistant_reply_grant(&fixture.db, &fixture, "bad source id", true, None)
            .unwrap_err();
        assert!(invalid.contains("invalid content source ID"), "{invalid}");
        let missing =
            set_assistant_reply_grant(&fixture.db, &fixture, "harness.missing", true, None)
                .unwrap_err();
        assert!(missing.contains("Source is not configured"), "{missing}");

        // A configured source without the assistant-text capability refuses
        // both grant and revoke clearly and initializes access info on denial.
        let unsupported = ConversationFixture::new_with_contract(
            "access-unsupported",
            REQUEST_SENTINEL,
            REPLY_SENTINEL,
            true,
            ContentProviderContract::Pi,
        );
        let snapshot: ReadSnapshot = 9u64.into();
        let unsupported_history = unsupported.store.history_identity().unwrap();
        let overview = load_conversation_overview(
            &unsupported.db,
            &unsupported,
            unsupported.scope(),
            snapshot,
            Some(&unsupported_history),
            None,
            None,
        )
        .unwrap();
        assert!(matches!(
            overview.permissions.reply,
            ConversationPermission::Unsupported(_)
        ));
        assert!(!overview.access.can_grant && !overview.access.granted);
        assert!(overview.reply.is_none());
        assert!(matches!(
            overview.reply_failure,
            Some(ConversationPartFailure::Unavailable(_))
        ));
        assert!(!overview_debug(&overview).contains(REPLY_SENTINEL));
        for grant in [true, false] {
            let error =
                set_assistant_reply_grant(&unsupported.db, &unsupported, SOURCE_ID, grant, None)
                    .unwrap_err();
            assert!(
                error.contains("assistant-text capability"),
                "unsupported capability must return its clear refusal: {error}"
            );
        }
        let still_unsupported = load_conversation_overview(
            &unsupported.db,
            &unsupported,
            unsupported.scope(),
            snapshot,
            Some(&unsupported_history),
            None,
            None,
        )
        .unwrap();
        assert!(!still_unsupported.access.granted && !still_unsupported.access.can_grant);
        assert!(still_unsupported.reply.is_none());

        // A configured-but-missing source still returns an initialized access
        // description with Denied state and no excerpt.
        let missing_scope = conversation::ConversationScope {
            source_id: ExtensionId::parse("harness.missing").unwrap(),
            session_id: SESSION_ID.into(),
            worker_id: None,
            turn_id: None,
        };
        let fixture_history = fixture.store.history_identity().unwrap();
        let missing_overview = load_conversation_overview(
            &fixture.db,
            &fixture,
            missing_scope,
            snapshot,
            Some(&fixture_history),
            None,
            None,
        )
        .unwrap();
        assert!(!missing_overview.access.can_grant && !missing_overview.access.granted);
        assert!(missing_overview.reply.is_none());
        assert!(matches!(
            missing_overview.reply_failure,
            Some(ConversationPartFailure::Denied(_))
        ));
        assert!(!overview_debug(&missing_overview).contains(REQUEST_SENTINEL));
    }

    #[test]
    fn conversation_dispatch_returns_independent_page_states() {
        let mut fixture =
            ConversationFixture::new("dispatch", REQUEST_SENTINEL, REPLY_SENTINEL, true);
        let (snapshot, history) = fixture.snapshot_and_history();
        let _scope = fixture.grant_scope();
        let anchor = agenturm_ui::WorkAnchor {
            source: SOURCE_ID.into(),
            session: SESSION_ID.into(),
            worker: None,
            turn: None,
        };
        let result = crate::cockpit_workflows::execute_prompt_with_config(
            &fixture.db,
            None,
            agenturm_ui::WorkCommand::Conversation {
                anchor: anchor.clone(),
                snapshot_id: snapshot,
                history_identity: Some(history.clone()),
                request_generation: 11,
            },
            Some(&fixture),
        )
        .unwrap();
        let agenturm_ui::WorkResult::Conversation(page) = result else {
            panic!("conversation page");
        };
        assert_eq!(page.request_generation, 11);
        assert_eq!(page.anchor, anchor);
        assert_eq!(page.snapshot_id, snapshot);
        assert_eq!(page.history_identity.as_deref(), Some(history.as_str()));
        let request = page.request.as_ref().expect("request part");
        assert_eq!(request.state, agenturm_ui::ConversationPartState::Available);
        assert_eq!(request.excerpt.as_deref(), Some(REQUEST_SENTINEL));
        let reply = page.reply.as_ref().expect("reply part");
        assert_eq!(reply.state, agenturm_ui::ConversationPartState::Available);
        assert_eq!(reply.excerpt.as_deref(), Some(REPLY_SENTINEL));
        assert_eq!(reply.finality, Some(agenturm_ui::ReplyFinality::Complete));
        let entry = page.reply_entry.as_ref().expect("reply entry");
        assert_eq!(entry.anchor.turn.as_deref(), Some(TURN_ID));
        assert_eq!(entry.finality, agenturm_ui::ReplyFinality::Complete);

        // Without the assistant grant the same request still shows, while the
        // reply carries PermissionRequired with no body or reply entry.
        fixture.revoke_content(
            &fixture.source_id,
            agenturm_store::ContentKind::OpenCodeAssistantText,
        );
        let result = crate::cockpit_workflows::execute_prompt_with_config(
            &fixture.db,
            None,
            agenturm_ui::WorkCommand::Conversation {
                anchor: anchor.clone(),
                snapshot_id: snapshot,
                history_identity: Some(history.clone()),
                request_generation: 12,
            },
            Some(&fixture),
        )
        .unwrap();
        let agenturm_ui::WorkResult::Conversation(page) = result else {
            panic!("conversation page");
        };
        assert_eq!(
            page.request.as_ref().unwrap().excerpt.as_deref(),
            Some(REQUEST_SENTINEL)
        );
        let reply = page.reply.as_ref().expect("reply part");
        assert!(reply.excerpt.is_none());
        assert!(matches!(
            reply.state,
            agenturm_ui::ConversationPartState::PermissionRequired(_)
        ));
        assert!(page.reply_entry.is_none());
        let debug = format!("{page:?}");
        assert!(!debug.contains(REPLY_SENTINEL), "{debug}");
    }

    #[test]
    fn live_snapshot_advance_keeps_coherent_excerpts_and_caches_unchanged_metadata() {
        let mut fixture =
            ConversationFixture::new("live-advance", REQUEST_SENTINEL, REPLY_SENTINEL, true);
        let _scope = fixture.grant_scope();
        let (snapshot_s1, history) = fixture.snapshot_and_history();
        // An unrelated observation advances the store snapshot after the page
        // was read, while the selected request/reply metadata stays coherent.
        let next_cursor = format!("{CURSOR}-advance");
        let mut writer = fixture.write_store();
        let mut identity = ObservationIdentity::session(SESSION_ID);
        identity.turn_id = Some(TURN_ID.into());
        ObservationStore::commit(
            &mut writer,
            SOURCE_ID,
            Some(CURSOR),
            &next_cursor,
            &[Observation {
                harness_id: fixture.source_id.clone(),
                event_id: "conversation:lifecycle-1".into(),
                revision: 0,
                identity,
                observed_at_unix_ns: 150,
                kind: ObservationKind::Lifecycle {
                    state: "running".into(),
                    reason_code: None,
                },
            }],
        )
        .unwrap();
        drop(writer);
        let mut document: Value =
            serde_json::from_slice(&fs::read(&fixture.sidecar_path).unwrap()).unwrap();
        document["cursor"] = json!(next_cursor);
        fs::write(
            &fixture.sidecar_path,
            serde_json::to_vec(&document).unwrap(),
        )
        .unwrap();

        let first = fixture.overview(snapshot_s1, &history).unwrap();
        assert!(first.stale.is_none(), "{:?}", first.stale);
        assert_eq!(
            first.request.as_ref().map(|excerpt| excerpt.text.as_str()),
            Some(REQUEST_SENTINEL)
        );
        assert_eq!(
            first.reply.as_ref().map(|excerpt| excerpt.text.as_str()),
            Some(REPLY_SENTINEL)
        );
        assert_eq!(
            first
                .reply_identity
                .as_ref()
                .and_then(|identity| identity.snapshot_id),
            Some(snapshot_s1)
        );
        assert_eq!(fixture.reply_proofs(), 1);

        // A 500 ms refresh with unchanged metadata/history/permissions must
        // not repeat full source proof and content reads.
        let second = fixture.overview(snapshot_s1, &history).unwrap();
        assert!(second.stale.is_none());
        assert_eq!(
            second.request.as_ref().map(|excerpt| excerpt.text.as_str()),
            Some(REQUEST_SENTINEL)
        );
        assert_eq!(
            second.reply.as_ref().map(|excerpt| excerpt.text.as_str()),
            Some(REPLY_SENTINEL)
        );
        assert_eq!(
            fixture.reply_proofs(),
            1,
            "unchanged metadata must reuse the verified cached overview"
        );

        // Live revocation still changes the permission fingerprint and clears
        // the reply immediately instead of serving the cached body.
        fixture.revoke_content(
            &fixture.source_id,
            agenturm_store::ContentKind::OpenCodeAssistantText,
        );
        let revoked = fixture.overview(snapshot_s1, &history).unwrap();
        assert!(revoked.stale.is_none());
        assert_eq!(
            revoked
                .request
                .as_ref()
                .map(|excerpt| excerpt.text.as_str()),
            Some(REQUEST_SENTINEL)
        );
        assert!(revoked.reply.is_none());
        assert!(matches!(
            revoked.reply_failure,
            Some(ConversationPartFailure::PermissionRequired(_))
        ));
    }

    #[test]
    fn newer_selected_reply_requires_refresh_and_recovers_at_new_snapshot() {
        let mut fixture =
            ConversationFixture::new("selected-advance", REQUEST_SENTINEL, REPLY_SENTINEL, true);
        let _scope = fixture.grant_scope();
        let (snapshot_s1, history) = fixture.snapshot_and_history();
        let next_cursor = format!("{CURSOR}-advance");
        let mut writer = fixture.write_store();
        let mut identity = ObservationIdentity::session(SESSION_ID);
        identity.turn_id = Some(TURN_ID.into());
        ObservationStore::commit(
            &mut writer,
            SOURCE_ID,
            Some(CURSOR),
            &next_cursor,
            &[Observation {
                harness_id: fixture.source_id.clone(),
                event_id: "conversation:assistant-2".into(),
                revision: 0,
                identity,
                observed_at_unix_ns: 300,
                kind: ObservationKind::Message {
                    role: "assistant".into(),
                },
            }],
        )
        .unwrap();
        drop(writer);
        let mut document: Value =
            serde_json::from_slice(&fs::read(&fixture.sidecar_path).unwrap()).unwrap();
        document["cursor"] = json!(next_cursor);
        document["messages"].as_array_mut().unwrap().push(json!({
            "event_id": "conversation:assistant-2",
            "turn_id": TURN_ID,
            "revision": 0,
            "observed_at_unix_ns": 300u64,
            "text": "CONVERSATION_REPLY_TWO_SENTINEL",
            "complete": true,
        }));
        fs::write(
            &fixture.sidecar_path,
            serde_json::to_vec(&document).unwrap(),
        )
        .unwrap();

        let stale = fixture.overview(snapshot_s1, &history).unwrap();
        assert_eq!(stale.stale.as_deref(), Some(CONVERSATION_REFRESH_REQUIRED));
        assert_eq!(stale.notice.as_deref(), Some(CONVERSATION_REFRESH_REQUIRED));
        assert_eq!(
            stale.request.as_ref().map(|excerpt| excerpt.text.as_str()),
            Some(REQUEST_SENTINEL)
        );
        assert!(stale.reply.is_none());
        assert!(matches!(
            &stale.reply_failure,
            Some(ConversationPartFailure::Stale(reason)) if reason == CONVERSATION_REFRESH_REQUIRED
        ));
        let debug = format!("{:?}", stale.reply_failure);
        assert!(
            !debug.contains("CONVERSATION_REPLY_TWO_SENTINEL"),
            "{debug}"
        );

        let (snapshot_s2, history_s2) = fixture.snapshot_and_history();
        assert_ne!(snapshot_s1, snapshot_s2);
        let recovered = fixture.overview(snapshot_s2, &history_s2).unwrap();
        assert!(recovered.stale.is_none(), "{:?}", recovered.stale);
        assert_eq!(
            recovered
                .reply
                .as_ref()
                .map(|excerpt| excerpt.text.as_str()),
            Some("CONVERSATION_REPLY_TWO_SENTINEL")
        );
    }

    #[test]
    fn progress_update_is_not_selected_over_substantive_final_answer() {
        const FINAL_BODY: &str = "FINAL_ANSWER_SENTINEL_7c1a";
        const PROGRESS_BODY: &str = "INCIDENTAL_PROGRESS_SENTINEL_2d4f";
        let mut fixture = ConversationFixture::new("progress", REQUEST_SENTINEL, FINAL_BODY, true);
        let progress_cursor = format!("{CURSOR}-progress");
        let progress_observation = {
            let mut writer = fixture.write_store();
            let mut identity = ObservationIdentity::session(SESSION_ID);
            identity.turn_id = Some(TURN_ID.into());
            ObservationStore::commit(
                &mut writer,
                SOURCE_ID,
                Some(CURSOR),
                &progress_cursor,
                &[Observation {
                    harness_id: fixture.source_id.clone(),
                    event_id: "conversation:assistant-progress".into(),
                    revision: 0,
                    identity,
                    observed_at_unix_ns: 250,
                    kind: ObservationKind::Message {
                        role: "assistant".into(),
                    },
                }],
            )
            .unwrap();
            "conversation:assistant-progress"
        };
        fs::write(
            &fixture.sidecar_path,
            serde_json::to_vec(&json!({
                "cursor": progress_cursor,
                "messages": [
                    {
                        "event_id": "conversation:assistant-1",
                        "turn_id": TURN_ID,
                        "revision": 0,
                        "observed_at_unix_ns": 200u64,
                        "text": FINAL_BODY,
                        "complete": true,
                    },
                    {
                        "event_id": progress_observation,
                        "turn_id": TURN_ID,
                        "revision": 0,
                        "observed_at_unix_ns": 250u64,
                        "text": PROGRESS_BODY,
                        "complete": false,
                        "progress": true,
                    }
                ],
            }))
            .unwrap(),
        )
        .unwrap();
        let (snapshot, history) = fixture.snapshot_and_history();
        let scope = fixture.grant_scope();
        let overview = fixture.overview(snapshot, &history).unwrap();
        let reply = overview.reply.as_ref().expect("substantive reply excerpt");
        assert_eq!(reply.text, FINAL_BODY);
        assert!(!reply.text.contains(PROGRESS_BODY));
        let identity = overview.reply_identity.as_ref().unwrap();
        assert_eq!(identity.event_id, "conversation:assistant-1");
        assert!(matches!(
            overview.reply_finality,
            Some(conversation::ReplyFinality::Complete)
        ));
        assert!(!overview_debug(&overview).contains(PROGRESS_BODY));
        assert!(
            fixture
                .store
                .current_content_grant(&scope)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn long_reply_excerpt_delivery_keeps_beginning_ending_and_marker() {
        let mut reply = "Reviewed the payment retry path.\n\n".to_owned();
        while reply.len() < 9_800 {
            reply.push_str("The retry loop keeps the refund marker for every duplicate payment. ");
        }
        reply.truncate(9_800);
        while !reply.is_char_boundary(reply.len()) {
            reply.pop();
        }
        reply.push_str("\n\nConclusion: Do not deploy.");
        let mut fixture = ConversationFixture::new("long-excerpt", REQUEST_SENTINEL, &reply, true);
        let (snapshot, history) = fixture.snapshot_and_history();
        let _scope = fixture.grant_scope();
        let overview = fixture.overview(snapshot, &history).unwrap();
        let text = &overview.reply.as_ref().expect("authorized long reply").text;
        assert!(text.starts_with("[Truncated excerpt:"), "{text:.160}");
        assert!(
            text.contains("Reviewed the payment retry path"),
            "{text:.260}"
        );
        assert!(text.contains("Do not deploy"), "{text:.400}");
        assert!(text.contains("omission") && text.contains("omitted"));
        assert!(text.len() <= 8 * 1024);
        assert!(!text.contains('\u{FFFD}'));
        assert_eq!(
            overview.reply_identity.as_ref().unwrap().event_id,
            "conversation:assistant-1"
        );
    }
}
