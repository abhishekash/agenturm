use super::*;
use agenturm_content::ResolvedSource;
use std::fs;

struct Fixture {
    root: PathBuf,
    resolved: ResolvedSource,
}

impl Fixture {
    fn new() -> Self {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "agenturm-default-prompts-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&root).unwrap();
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
            &linux::resolver(self),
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
    use sha2::{Digest, Sha256};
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
    fs::write(&catalog, serde_json::to_vec(&serde_json::json!({
        "version": 1, "plugins": [{
            "plugin_id": fixture.resolved.plugin_id, "adapter": fixture.resolved.adapter,
            "sha256": fixture.resolved.artifact_sha256, "protocol": 1,
            "features": fixture.resolved.features, "observation_format": "agenturm-observations/1",
        }],
    })).unwrap()).unwrap();
    let config = fixture.root.join("config.json");
    fs::write(&config, serde_json::to_vec(&serde_json::json!({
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
            scope.source_id(),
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
        scope.source_id(),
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
