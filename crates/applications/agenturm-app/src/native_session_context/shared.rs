//! Shared native roster loading and fencing (Linux and macOS).
//!
//! The pinned-snapshot, source-authority, registered-reader collection and
//! delivery fencing here is platform-shared. Provider-native parsing stays in
//! the harness crates behind `agenturm-roster-api`; generic host code matches
//! registrations by format/default plugin and contains no provider branches.

use agenturm_store::{SessionPage, Store};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

use super::registered;
use super::{NativeContext, SessionKey};
use crate::discovery::SourceAuthority;
use unicode_segmentation::UnicodeSegmentation;

pub(super) fn load(
    store: Option<&Store>,
    history: &Path,
    page: &SessionPage,
    authority: Option<&SourceAuthority>,
) -> BTreeMap<SessionKey, NativeContext> {
    let (Some(store), Some(authority)) = (store, authority) else {
        return BTreeMap::new();
    };
    if page.sessions.is_empty() {
        return BTreeMap::new();
    }
    let Some(mut result) = load_bound(store, history, page, authority) else {
        return BTreeMap::new();
    };
    // Native file clocks are live-collection evidence. An explicit archive
    // must keep its retained ordering even when copied files have fresh mtimes.
    if authority.follow.is_none() {
        for context in result.values_mut() {
            context.native_updated_at_unix_ns = None;
        }
    }
    result
}

fn load_bound(
    store: &Store,
    history: &Path,
    page: &SessionPage,
    authority: &SourceAuthority,
) -> Option<BTreeMap<SessionKey, NativeContext>> {
    let identity = store.history_identity().ok()?;
    store
        .verify_native_context_snapshot(page.snapshot_id)
        .ok()?;
    let current = Store::open_read_only(history).ok()?;
    if current.history_identity().ok()? != identity {
        return None;
    }
    current
        .verify_native_context_snapshot(page.snapshot_id)
        .ok()?;
    let sources = page
        .sessions
        .iter()
        .map(|row| row.harness_id.as_str())
        .collect::<BTreeSet<_>>();
    let recovered = authority.follow.as_ref().map_or_else(Vec::new, |follow| {
        let current = authority
            .sources
            .iter()
            .map(|source| source.source_id.as_str())
            .collect::<BTreeSet<_>>();
        let wanted = sources
            .difference(&current)
            .map(|source| (*source).to_owned())
            .collect();
        follow
            .authorize_retained_sources(&wanted)
            .unwrap_or_default()
    });
    let mut seen = BTreeSet::new();
    let mut authorized_sources = Vec::new();
    for source in authority.sources.iter().rev().chain(&recovered) {
        if !seen.insert(source.source_id.as_str()) {
            continue;
        }
        authorized_sources.push(source.clone());
    }
    let (groups, pages) =
        registered::collect_contexts(&current, page, authority, &authorized_sources);

    let current = Store::open_read_only(history).ok()?;
    if current.history_identity().ok()? != identity {
        return None;
    }
    current
        .verify_native_context_snapshot(page.snapshot_id)
        .ok()?;
    let mut result = BTreeMap::new();
    for group in groups {
        group.deliver(&current, &mut result);
    }
    for page in pages {
        page.deliver(&current, &mut result);
    }
    Some(result)
}

pub(super) fn label(value: Option<&str>) -> Option<String> {
    let value = value?.trim();
    if value.is_empty() || !safe_display(value) {
        return None;
    }
    const LIMIT: usize = 256;
    if value.len() <= LIMIT {
        return Some(value.to_owned());
    }
    let end = value
        .grapheme_indices(true)
        .map(|(offset, grapheme)| offset + grapheme.len())
        .take_while(|end| *end <= LIMIT - '…'.len_utf8())
        .last()?;
    Some(format!("{}…", &value[..end]))
}

pub(super) fn safe_display(value: &str) -> bool {
    !value.chars().any(|c| c.is_control()
        || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
}

pub(super) fn workspace(value: Option<&str>) -> Option<String> {
    let value = value?;
    let path = Path::new(value);
    if value.len() > 1024
        || !path.is_absolute()
        || path.components().any(|part| part == Component::ParentDir)
        || !safe_display(value)
    {
        return None;
    }
    Some(value.to_owned())
}

#[cfg(test)]
mod tests {
    use super::super::p003_fixtures as p003;
    use super::*;
    use crate::discovery::AuthorizedSource;
    use agenturm_kernel::{ExtensionId, Observation, ObservationIdentity, ObservationKind};
    use agenturm_store::{
        ObservationBatch, SessionQuery, WorkspaceAnchor, WorkspaceGitSnapshot, WorkspaceLedger,
    };
    use sha2::{Digest as _, Sha256};
    use std::fs;
    use std::os::unix::fs::MetadataExt;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    const CODEX: &str = "example.rust-codex-harness";
    const CLAUDE: &str = "example.rust-claude-harness";
    const MAX_CLAUDE_PREFIX: u64 = 16 * 1024 * 1024;

    fn hash(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    fn key(source: &str, session: &str) -> SessionKey {
        SessionKey::new(ExtensionId::parse(source).unwrap(), session, None)
    }

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "agenturm-native-roster-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(root.join("codex/sessions")).unwrap();
            // On Darwin the system temp directory arrives through /var, which
            // is a symlink to /private/var; descriptor-relative no-follow
            // opens (RegularFile) correctly refuse symlinked components.
            // Resolve the trusted test root once, as configured source roots
            // are resolved. Production identity/no-follow checks are unchanged.
            let root = root.canonicalize().unwrap();
            Self(root)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn seed(
        store: &mut Store,
        path: PathBuf,
        plugin: &str,
        source: &str,
        session: &str,
        transcript: &str,
    ) -> AuthorizedSource {
        seed_with_worker(store, path, plugin, source, session, None, transcript)
    }

    fn seed_with_worker(
        store: &mut Store,
        path: PathBuf,
        plugin: &str,
        source: &str,
        session: &str,
        worker: Option<&str>,
        transcript: &str,
    ) -> AuthorizedSource {
        fs::write(&path, transcript).unwrap();
        let stamp = fs::metadata(&path).unwrap();
        let header = transcript.split_inclusive('\n').next().unwrap();
        let header_digest = hash(header.as_bytes());
        let dev = stamp.dev();
        let ino = stamp.ino();
        let generation = hash(format!("{dev}:{ino}:{header_digest}").as_bytes());
        let cursor = format!(
            "v2:{dev}:{ino}:{}:{}:{header_digest}:{generation}:",
            transcript.len(),
            hash(transcript.as_bytes()),
        );
        let name = ExtensionId::parse(source).unwrap();
        let observations = match worker {
            Some(worker) => vec![
                Observation {
                    harness_id: name.clone(),
                    event_id: "explicit-session".into(),
                    revision: 0,
                    identity: ObservationIdentity::session(session),
                    observed_at_unix_ns: 1000,
                    kind: ObservationKind::Relationship {
                        relationship_kind: agenturm_kernel::RelationshipKind::Delegated,
                        parent_session_id: "parent-fixture".into(),
                    },
                },
                Observation {
                    harness_id: name,
                    event_id: "worker-lifecycle".into(),
                    revision: 0,
                    identity: ObservationIdentity {
                        worker_id: Some(worker.into()),
                        turn_id: Some("turn-fixture".into()),
                        ..ObservationIdentity::session(session)
                    },
                    observed_at_unix_ns: 1001,
                    kind: ObservationKind::Lifecycle {
                        state: "running".into(),
                        reason_code: None,
                    },
                },
            ],
            None => vec![Observation {
                harness_id: name,
                event_id: "explicit-session".into(),
                revision: 0,
                identity: ObservationIdentity::session(session),
                observed_at_unix_ns: 1000,
                kind: ObservationKind::SessionStarted,
            }],
        };
        let batch =
            ObservationBatch::from_observations(source, None, &cursor, &observations).unwrap();
        store.commit_batch(&batch).unwrap();
        AuthorizedSource {
            source_id: source.into(),
            plugin_id: plugin.into(),
            source_root: path,
        }
    }

    fn synthetic_rich_read(
        request: agenturm_roster_api::LabelRead<'_>,
    ) -> agenturm_roster_api::RichLabels {
        use agenturm_roster_api::{RichSessionLabel, SessionOwnerKey};
        request
            .owners
            .iter()
            .map(|(session, worker)| {
                (
                    SessionOwnerKey {
                        session_id: session.clone(),
                        worker_id: worker.clone(),
                    },
                    RichSessionLabel {
                        title: Some("Synthetic explicit".into()),
                        inferred_title: Some("Synthetic opt-in".into()),
                        workspace: Some("/work/synthetic".into()),
                        agent_name: Some("Ada".into()),
                        agent_role: Some("reviewer".into()),
                        agent_path: Some("root/ada".into()),
                        model_provider: Some("fixture-provider".into()),
                        partial_title: false,
                        updated_at_unix_ns: Some(42),
                    },
                )
            })
            .collect()
    }

    fn synthetic_wrong_worker_read(
        request: agenturm_roster_api::LabelRead<'_>,
    ) -> agenturm_roster_api::RichLabels {
        use agenturm_roster_api::{RichSessionLabel, SessionOwnerKey};
        request
            .owners
            .keys()
            .map(|session| {
                (
                    SessionOwnerKey {
                        session_id: session.clone(),
                        worker_id: None,
                    },
                    RichSessionLabel {
                        title: Some("Borrowed parent label".into()),
                        ..Default::default()
                    },
                )
            })
            .collect()
    }

    static RICH_FIXTURE: agenturm_roster_api::RichRegistration =
        agenturm_roster_api::RichRegistration {
            reader: agenturm_roster_api::RichReader {
                format: "fixture-rich/1",
                default_plugin: "fixture.rich",
                read: synthetic_rich_read,
                companions_current: None,
            },
            witnessed: None,
        };

    static WRONG_WORKER_RICH: agenturm_roster_api::RichRegistration =
        agenturm_roster_api::RichRegistration {
            reader: agenturm_roster_api::RichReader {
                format: "fixture-rich-wrong/1",
                default_plugin: "fixture.rich.wrong",
                read: synthetic_wrong_worker_read,
                companions_current: None,
            },
            witnessed: None,
        };

    #[test]
    fn synthetic_rich_registration_preserves_exact_owner_and_keeps_legacy_plugins() {
        use agenturm_roster_api::LabelRead;

        let scratch = Scratch::new();
        let mut store = Store::open_collector(scratch.0.join("history.sqlite")).unwrap();
        let source = seed_with_worker(
            &mut store,
            scratch.0.join("synthetic-rich.member"),
            "fixture.rich",
            "fixture.rich.source",
            "owner",
            Some("child"),
            "synthetic\n",
        );
        let page = store.query_sessions(&SessionQuery::latest(4)).unwrap();
        let mut delivered = BTreeMap::new();
        for group in
            registered::collect_rich_for_test(&store, &page, vec![(&source, &RICH_FIXTURE)])
        {
            group.deliver(&store, &mut delivered);
        }
        let owner = SessionKey::new(
            ExtensionId::parse("fixture.rich.source").unwrap(),
            "owner",
            Some("child".into()),
        );
        let context = &delivered[&owner];
        assert_eq!(context.title.as_deref(), Some("Synthetic explicit"));
        assert_eq!(context.inferred_title.as_deref(), Some("Synthetic opt-in"));
        assert_eq!(context.workspace.as_deref(), Some("/work/synthetic"));
        assert_eq!(context.agent_name.as_deref(), Some("Ada"));
        assert_eq!(context.agent_role.as_deref(), Some("reviewer"));
        assert_eq!(context.agent_path.as_deref(), Some("root/ada"));
        assert_eq!(context.model_provider.as_deref(), Some("fixture-provider"));
        assert_eq!(context.native_updated_at_unix_ns, Some(42));

        // A rich reader that returns a parent/session-level key for a worker
        // request cannot borrow delivery into the worker owner.
        let wrong =
            registered::collect_rich_for_test(&store, &page, vec![(&source, &WRONG_WORKER_RICH)]);
        assert!(wrong.is_empty());

        // The legacy Registration/Reader contract remains source-compatible
        // and still works through the legacy collect entry.
        let legacy_source = seed(
            &mut store,
            scratch.0.join("legacy.member"),
            "fixture.legacy",
            "fixture.legacy.source",
            "legacy-owner",
            "legacy\n",
        );
        use agenturm_roster_api::{Labels, Reader, Registration, SessionLabel};
        const LEGACY: Registration = Registration {
            reader: Reader {
                format: "fixture-legacy/1",
                default_plugin: "fixture.legacy",
                read: |_| Labels::new(),
                companions_current: None,
            },
            witnessed: None,
        };
        let legacy_page = store.query_sessions(&SessionQuery::latest(4)).unwrap();
        let mut legacy_labels = BTreeMap::new();
        let legacy_groups =
            registered::collect(&store, &legacy_page, vec![(&legacy_source, &LEGACY)]);
        for group in legacy_groups {
            group.deliver(&store, &mut legacy_labels);
        }
        assert!(legacy_labels.is_empty());
        // Direct legacy reader invocation is unchanged.
        let cursor = store
            .source_cursor(&legacy_source.source_id)
            .unwrap()
            .unwrap();
        let mut file = fs::File::open(&legacy_source.source_root).unwrap();
        let mut budget = 4096;
        let labels = (LEGACY.reader.read)(LabelRead {
            path: &legacy_source.source_root,
            file: &mut file,
            cursor: &cursor,
            owners: &BTreeMap::from([("legacy-owner".to_owned(), None)]),
            byte_budget: &mut budget,
        });
        assert!(labels.is_empty());
        let _ = SessionLabel::default();
    }

    #[test]
    fn independent_registered_reader_can_witness_a_pinned_owner_without_a_payload() {
        use agenturm_roster_api::{Labels, Reader, Registration, SessionLabel};

        const FIXTURE: Registration = Registration {
            reader: Reader {
                format: "fixture-labels/1",
                default_plugin: "fixture.compatible",
                read: |_| Labels::new(),
                companions_current: None,
            },
            witnessed: Some(|request, admitted| {
                assert!(!admitted("another-owner", "explicit-session"));
                let mut labels = Labels::new();
                for owner in request.owners.keys() {
                    if admitted(owner, "explicit-session") {
                        labels.insert(
                            owner.clone(),
                            SessionLabel {
                                title: Some("Reconcile invoices".into()),
                                ..Default::default()
                            },
                        );
                    }
                }
                labels
            }),
        };
        let scratch = Scratch::new();
        let mut store = Store::open_collector(scratch.0.join("history.sqlite")).unwrap();
        let source = seed(
            &mut store,
            scratch.0.join("member"),
            "fixture.compatible",
            "fixture.billing",
            "owner",
            "synthetic receipt\n",
        );
        let page = store.query_sessions(&SessionQuery::latest(2)).unwrap();
        let collect = |store: &Store| {
            let mut labels = BTreeMap::new();
            for group in registered::collect(store, &page, vec![(&source, &FIXTURE)]) {
                group.deliver(store, &mut labels);
            }
            labels
        };
        let key = key("fixture.billing", "owner");
        assert_eq!(
            collect(&store)[&key].title.as_deref(),
            Some("Reconcile invoices")
        );
        store.prune_observations_before(1001).unwrap();
        assert!(collect(&store).is_empty());
    }

    #[test]
    fn registered_jsonl_label_needs_the_exact_worker_and_committed_bytes() {
        use agenturm_roster_api::LabelRead;

        let scratch = Scratch::new();
        let mut store = Store::open_collector(scratch.0.join("history.sqlite")).unwrap();
        let path = scratch.0.join("member.jsonl");
        let raw = concat!(
            r#"{"type":"session","id":"header","sessionId":"owner","agentId":"child","cwd":"/work/cart"}"#,
            "\n",
            r#"{"type":"custom","name":{"text":"ignore this unrelated field"}}"#,
            "\n",
            r#"{"type":"session_info","name":"Old label"}"#,
            "\n",
            r#"{"type":"session_info","agentId":"child","name":"New label"}"#,
            "\n",
        );
        let source = seed(
            &mut store,
            path,
            "fixture.compatible",
            "local.member",
            "owner",
            raw,
        );
        let cursor = store.source_cursor(&source.source_id).unwrap().unwrap();
        let registration =
            registered::reader(&source.plugin_id, Some("pi-session-info/1")).unwrap();
        let read = |owner: &str, worker: Option<&str>, mut budget: u64| {
            let mut regular =
                agenturm_store::RegularFile::open_no_follow(&source.source_root).unwrap();
            (registration.reader.read)(LabelRead {
                path: &source.source_root,
                file: regular.file_mut(),
                cursor: &cursor,
                owners: &BTreeMap::from([(owner.to_owned(), worker.map(str::to_owned))]),
                byte_budget: &mut budget,
            })
        };
        assert!(read("header", Some("child"), 4096).is_empty());
        assert!(read("owner", Some("sibling"), 4096).is_empty());
        assert!(read("owner", None, 4096).is_empty());
        let full = read("owner", Some("child"), 4096);
        assert_eq!(full["owner"].title.as_deref(), Some("New label"));
        let bounded = read("owner", Some("child"), 0);
        assert!(bounded["owner"].title.is_none() && bounded["owner"].partial_title);
        assert_eq!(bounded["owner"].workspace.as_deref(), Some("/work/cart"));
        // Same inode and header, and an equally long rewritten prefix.
        fs::write(&source.source_root, raw.replace("New label", "Bad label")).unwrap();
        assert!(read("owner", Some("child"), 4096).is_empty());
    }

    #[test]
    fn synthetic_unknown_plugin_enriches_exact_owner_and_denies_stale_reads() {
        // P-003-shaped Pi source (session + session_info + user message),
        // admitted through a committed batch and enriched only via the
        // shared registered path keyed by packaged roster format. The
        // plugin id is unfamiliar to the host: no provider-name branch.
        let build = |header_agent: Option<&str>, info_agent: Option<&str>| {
            let scratch = Scratch::new();
            let db = scratch.0.join("history.sqlite");
            let mut writer = Store::open_collector(&db).unwrap();
            let workspace = scratch.0.join("workspaces/draft review \u{2013} ünïcode");
            let mut header = serde_json::json!({
                "type": "session", "id": "pi-session-003", "sessionId": "pi-session-003",
                "cwd": workspace.to_string_lossy(),
            });
            if let Some(agent) = header_agent {
                header["agentId"] = serde_json::json!(agent);
            }
            let mut info = serde_json::json!({
                "type": "session_info", "sessionId": "pi-session-003",
                "name": "Pi explicit title",
            });
            if let Some(agent) = info_agent {
                info["agentId"] = serde_json::json!(agent);
            }
            let transcript = format!(
                "{header}\n{info}\n{}\n",
                serde_json::json!({
                    "type": "message", "id": "pi-turn-001",
                    "timestamp": "2026-11-20T12:00:00Z",
                    "message": {"role": "user", "content": "synthetic prompt fixture"},
                })
            );
            let source = seed(
                &mut writer,
                scratch.0.join("pi-session.jsonl"),
                "fixture.compatible",
                "fixture.synthetic",
                "pi-session-003",
                &transcript,
            );
            drop(writer);
            let store = Store::open_read_only(&db).unwrap();
            let page = store.query_sessions(&SessionQuery::latest(4)).unwrap();
            let authority = SourceAuthority {
                sources: vec![source],
                codex_home: None,
                follow: None,
                provider_display_names: Default::default(),
                roster_formats: BTreeMap::from([(
                    "fixture.compatible".to_owned(),
                    "pi-session-info/1".into(),
                )]),
            };
            (scratch, db, store, page, authority, workspace)
        };
        let key = key("fixture.synthetic", "pi-session-003");

        // Correct (session-level) owner enriches title and workspace.
        let (scratch, db, store, page, authority, workspace) = build(None, None);
        let loaded = load(Some(&store), &db, &page, Some(&authority));
        assert_eq!(loaded[&key].title.as_deref(), Some("Pi explicit title"));
        assert_eq!(
            loaded[&key].workspace.as_deref(),
            Some(workspace.to_string_lossy().as_ref())
        );
        drop(store);
        // Advanced snapshot: pruning past the committed observation
        // invalidates the pinned page, so the stale read delivers nothing.
        let mut writer = Store::open_collector(&db).unwrap();
        writer.prune_observations_before(1001).unwrap();
        drop(writer);
        let store = Store::open_read_only(&db).unwrap();
        assert!(
            load(Some(&store), &db, &page, Some(&authority)).is_empty(),
            "advanced snapshot must deliver no label"
        );
        // New DB incarnation: a different history identity denies everything.
        // (The writer-lease identity initializer is Linux-only in the store.)
        #[cfg(target_os = "linux")]
        let replacement = scratch.0.join("replacement.sqlite");
        #[cfg(target_os = "linux")]
        {
            let mut other = Store::open_collector(&replacement).unwrap();
            other.ensure_history_identity().unwrap();
            drop(other);
            assert!(
                load(Some(&store), &replacement, &page, Some(&authority)).is_empty(),
                "replaced history incarnation must deliver no label"
            );
        }

        // Wrong worker in the header: the reader refuses the owner outright.
        let (_scratch, db, store, page, authority, _workspace) =
            build(Some("child-worker"), Some("child-worker"));
        let loaded = load(Some(&store), &db, &page, Some(&authority));
        assert!(
            !loaded.contains_key(&key),
            "wrong-worker header must deliver no label"
        );

        // Wrong worker only on session_info: workspace may label, but the
        // explicit title is withheld.
        let (_scratch, db, store, page, authority, _workspace) = build(None, Some("child-worker"));
        let loaded = load(Some(&store), &db, &page, Some(&authority));
        assert!(
            loaded
                .get(&key)
                .and_then(|ctx| ctx.title.as_deref())
                .is_none(),
            "wrong-worker session_info must withhold the title"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn codex_state_names_retained_sessions_outside_the_followed_sources() {
        let scratch = Scratch::new();
        let db = scratch.0.join("history.sqlite");
        let mut writer = Store::open_collector(&db).unwrap();
        let home = scratch.0.join("codex");
        let sources = home.join("sessions");
        fs::create_dir_all(&sources).unwrap();
        let transcript = |session: &str| {
            format!(
                r#"{{"type":"session_meta","payload":{{"id":"{session}","cwd":"/work/{session}","source":"cli"}}}}"#,
            ) + "\n"
        };
        let seed_codex = |writer: &mut Store, name: &str, session: &str| {
            let path = sources.join(format!("{name}.jsonl"));
            let source = format!(
                "harness.codex.{}",
                &hash(path.to_str().unwrap().as_bytes())[..32]
            );
            let authorized = seed(writer, path, CODEX, &source, session, &transcript(session));
            (source, authorized)
        };
        let (newer_source, newer) = seed_codex(&mut writer, "newer", "newer");
        let (older_source, older) = seed_codex(&mut writer, "older", "older");
        let (index_source, index) = seed_codex(&mut writer, "index", "index");
        // Only the newest source is authorized. The older rows remain in saved
        // history and must still receive the labels Codex already recorded.
        assert_eq!(&newer.source_id, &newer_source);
        assert_eq!(older.source_root, sources.join("older.jsonl"));
        assert_eq!(index.source_root, sources.join("index.jsonl"));
        let state = home.join("state_5.sqlite");
        {
            let native = rusqlite::Connection::open(&state).unwrap();
            native
                .execute_batch(
                    "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT,
                       title TEXT, name TEXT, cwd TEXT, agent_nickname TEXT, agent_role TEXT,
                       agent_path TEXT, model_provider TEXT, updated_at_ms INTEGER,
                       first_user_message TEXT);",
                )
                .unwrap();
            native
                .execute(
                    "INSERT INTO threads VALUES
                       ('older', ?1, 'Retained background fix', NULL, '/work/older',
                        'Faraday', NULL, NULL, 'local', 1000, 'private body'),
                       ('newer', ?2, 'Current task', NULL, '/work/newer',
                        'Sartre', NULL, NULL, 'local', 2000, 'private body'),
                       ('index', ?3, 'private body', NULL, NULL,
                        NULL, NULL, NULL, NULL, 3000, 'private body')",
                    rusqlite::params![
                        older.source_root.to_str().unwrap(),
                        newer.source_root.to_str().unwrap(),
                        index.source_root.to_str().unwrap(),
                    ],
                )
                .unwrap();
        }
        fs::write(
            home.join("session_index.jsonl"),
            concat!(
                r#"{"id":"older","thread_name":"Stale duplicate","updated_at":"2026-11-23T10:00:00Z"}"#,
                "\n",
                r#"{"id":"index","thread_name":"Renamed from the native index","updated_at":"2026-11-23T10:00:00Z"}"#,
                "\n",
            ),
        )
        .unwrap();
        drop(writer);
        // Codex keeps thread metadata after it moves or removes the rollout.
        fs::remove_file(&older.source_root).unwrap();

        let store = Store::open_read_only(&db).unwrap();
        let page = store.query_sessions(&SessionQuery::latest(20)).unwrap();
        let authority = SourceAuthority {
            sources: vec![newer],
            codex_home: Some(home),
            follow: None,
            provider_display_names: Default::default(),
            roster_formats: Default::default(),
        };
        let loaded = load(Some(&store), &db, &page, Some(&authority));

        let older = &loaded[&key(&older_source, "older")];
        assert_eq!(older.title.as_deref(), Some("Retained background fix"));
        assert_eq!(older.agent_name.as_deref(), Some("Faraday"));
        assert_eq!(older.workspace.as_deref(), Some("/work/older"));
        // The index name wins only where no displayable state title exists.
        let index = &loaded[&key(&index_source, "index")];
        assert_eq!(
            index.title.as_deref(),
            Some("Renamed from the native index")
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn codex_state_metadata_survives_missing_rollout_and_rejects_mismatched_source() {
        let scratch = Scratch::new();
        let db = scratch.0.join("history.sqlite");
        let mut writer = Store::open_collector(&db).unwrap();
        let home = scratch.0.join("codex");
        let sources = home.join("sessions");
        let member = sources.join("retained.jsonl");
        let id = format!(
            "harness.codex.{}",
            &hash(member.to_str().unwrap().as_bytes())[..32]
        );
        let transcript = concat!(
            r#"{"type":"session_meta","payload":{"id":"exact","cwd":"/work/retained","source":"cli"}}"#,
            "\n",
        );
        seed(&mut writer, member.clone(), CODEX, &id, "exact", transcript);
        fs::write(
            home.join("session_index.jsonl"),
            concat!(
                r#"{"id":"exact","thread_name":"Retained native task","updated_at":"2026-11-23T10:00:00Z"}"#,
                "\n",
            ),
        )
        .unwrap();
        let state = home.join("state_5.sqlite");
        {
            let native = rusqlite::Connection::open(&state).unwrap();
            native
                .execute_batch(
                    "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT,
                       title TEXT, name TEXT, cwd TEXT, agent_nickname TEXT, agent_role TEXT,
                       agent_path TEXT, model_provider TEXT, updated_at_ms INTEGER,
                       first_user_message TEXT);",
                )
                .unwrap();
            native
                .execute(
                    "INSERT INTO threads VALUES
                       ('exact', ?1, NULL, 'Retained native task', '/work/retained',
                        'Faraday', NULL, NULL, 'local', 1000, NULL)",
                    [member.to_str().unwrap()],
                )
                .unwrap();
        }
        drop(writer);

        let store = Store::open_read_only(&db).unwrap();
        let page = store.query_sessions(&SessionQuery::latest(20)).unwrap();
        let follow = serde_json::from_value(serde_json::json!({
            "codex_root": sources.clone(),
            "pi_root": scratch.0.join("pi"),
            "sessions_per_harness": 1,
        }))
        .unwrap();
        let authority = SourceAuthority {
            sources: Vec::new(),
            roster_formats: Default::default(),
            provider_display_names: Default::default(),
            codex_home: Some(home),
            follow: Some(follow),
        };
        let loaded = load(Some(&store), &db, &page, Some(&authority));
        let key = key(&id, "exact");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[&key].title.as_deref(), Some("Retained native task"));
        assert_eq!(loaded[&key].agent_name.as_deref(), Some("Faraday"));
        assert_eq!(loaded[&key].workspace.as_deref(), Some("/work/retained"));

        fs::rename(&member, scratch.0.join("original.jsonl")).unwrap();
        fs::write(member, transcript).unwrap();
        let retained = load(Some(&store), &db, &page, Some(&authority));
        assert_eq!(
            retained[&key].title.as_deref(),
            Some("Retained native task")
        );
        assert_eq!(retained[&key].workspace.as_deref(), Some("/work/retained"));

        let native = rusqlite::Connection::open(&state).unwrap();
        native
            .execute(
                "UPDATE threads SET rollout_path=?1 WHERE id='exact'",
                [sources.join("different.jsonl").to_str().unwrap()],
            )
            .unwrap();
        drop(native);
        assert!(!load(Some(&store), &db, &page, Some(&authority)).contains_key(&key));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn codex_index_renames_only_the_bound_session_and_rejects_duplicate_and_replaced_sources() {
        let scratch = Scratch::new();
        let db = scratch.0.join("history.sqlite");
        let mut store = Store::open_collector(&db).unwrap();
        let home = scratch.0.join("codex");
        let member = |name: &str| home.join("sessions").join(format!("{name}.jsonl"));
        let bound = seed(
            &mut store,
            member("bound"),
            CODEX,
            "harness.codex.bound",
            "exact",
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"exact\",\"cwd\":\"/work/alpha\",\"agent_nickname\":\"Scout\",\"model_provider\":\"native\"}}\n",
        );
        let one = seed(
            &mut store,
            member("one"),
            CODEX,
            "harness.codex.one",
            "same",
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"same\",\"cwd\":\"/work/one\"}}\n",
        );
        let two = seed(
            &mut store,
            member("two"),
            CODEX,
            "harness.codex.two",
            "same",
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"same\",\"cwd\":\"/work/two\"}}\n",
        );
        let index = home.join("session_index.jsonl");
        fs::write(&index, concat!(
            "{\"id\":\"exact\",\"thread_name\":\"First title\",\"updated_at\":\"2026-11-01T00:00:00Z\"}\n",
            "{\"id\":\"same\",\"thread_name\":\"Ambiguous title\",\"updated_at\":\"2026-11-01T00:00:00Z\"}\n",
            "{\"id\":\"foreign\",\"thread_name\":\"No retained link\",\"updated_at\":\"2026-11-01T00:00:00Z\"}\n",
        )).unwrap();
        let authority = SourceAuthority {
            sources: vec![bound, one, two],
            roster_formats: Default::default(),
            provider_display_names: Default::default(),
            codex_home: Some(home.clone()),
            follow: None,
        };
        let page = store.query_sessions(&SessionQuery::latest(20)).unwrap();
        let exact = key("harness.codex.bound", "exact");
        let first = load(Some(&store), &db, &page, Some(&authority));
        assert_eq!(first[&exact].title.as_deref(), Some("First title"));
        assert_eq!(first[&exact].agent_name.as_deref(), Some("Scout"));
        assert_eq!(first[&exact].model_provider.as_deref(), Some("native"));
        assert_eq!(first[&exact].workspace.as_deref(), Some("/work/alpha"));
        for (id, cwd) in [("one", "/work/one"), ("two", "/work/two")] {
            let row = &first[&key(&format!("harness.codex.{id}"), "same")];
            assert!(row.title.is_none());
            assert_eq!(row.workspace.as_deref(), Some(cwd));
        }
        assert!(first.keys().all(|key| key.session_id != "foreign"));

        use std::fs::OpenOptions;
        use std::io::Write;
        OpenOptions::new().append(true).open(&index).unwrap().write_all(
            b"{\"id\":\"exact\",\"thread_name\":\"Renamed title\",\"updated_at\":\"2026-11-02T00:00:00Z\"}\n",
        ).unwrap();
        let renamed = load(Some(&store), &db, &page, Some(&authority));
        assert_eq!(renamed[&exact].title.as_deref(), Some("Renamed title"));
        assert_eq!(
            renamed.keys().collect::<Vec<_>>(),
            first.keys().collect::<Vec<_>>()
        );

        let duplicate_time = b"{\"id\":\"exact\",\"thread_name\":\"Conflict on same revision\",\"updated_at\":\"2026-11-02T00:00:00Z\"}\n";
        OpenOptions::new()
            .append(true)
            .open(&index)
            .unwrap()
            .write_all(duplicate_time)
            .unwrap();
        assert!(
            load(Some(&store), &db, &page, Some(&authority))[&exact]
                .title
                .is_none()
        );

        let replacement = scratch.0.join("other-history.sqlite");
        let mut other = Store::open_collector(&replacement).unwrap();
        other.ensure_history_identity().unwrap();
        assert!(load(Some(&store), &replacement, &page, Some(&authority)).is_empty());
        assert!(load(Some(&store), &db, &page, None).is_empty());
        assert!(load(None, &db, &page, Some(&authority)).is_empty());
        fs::rename(member("bound"), member("old")).unwrap();
        fs::copy(member("old"), member("bound")).unwrap();
        assert!(!load(Some(&store), &db, &page, Some(&authority)).contains_key(&exact));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn claude_first_request_is_not_a_default_label() {
        let scratch = Scratch::new();
        let db = scratch.0.join("history.sqlite");
        let mut store = Store::open_collector(&db).unwrap();
        let source = seed(
            &mut store,
            scratch.0.join("claude-inferred.jsonl"),
            CLAUDE,
            "harness.claude.inferred",
            "exact",
            "{\"type\":\"user\",\"sessionId\":\"exact\",\"cwd\":\"/work/task\",\"message\":{\"role\":\"user\",\"content\":\"are there uncommitted changes in main ?\"}}\n",
        );
        let authority = SourceAuthority {
            sources: vec![source],
            codex_home: None,
            follow: None,
            roster_formats: Default::default(),
            provider_display_names: Default::default(),
        };
        let page = store.query_sessions(&SessionQuery::latest(20)).unwrap();
        let hidden = load(Some(&store), &db, &page, Some(&authority));
        let context = &hidden[&key("harness.claude.inferred", "exact")];
        assert!(context.title.is_none());
        assert!(context.inferred_title.is_none());
        assert!(!format!("{context:?}").contains("uncommitted"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn claude_explicit_records_stay_scoped_and_saved_task_and_project_take_precedence() {
        let scratch = Scratch::new();
        let db = scratch.0.join("history.sqlite");
        let mut store = Store::open_collector(&db).unwrap();
        let source = seed(
            &mut store,
            scratch.0.join("claude.jsonl"),
            CLAUDE,
            "harness.claude.main",
            "exact",
            concat!(
                "{\"type\":\"user\",\"sessionId\":\"exact\",\"cwd\":\"/work/native\",\"message\":{\"content\":\"Prompt must never label roster\"}}\n",
                "{\"type\":\"custom-title\",\"sessionId\":\"exact\",\"customTitle\":\"First Claude name\"}\n",
                "{\"type\":\"custom-title\",\"sessionId\":\"exact\",\"customTitle\":\"Renamed Claude work\"}\n",
                "{\"type\":\"agent-name\",\"sessionId\":\"exact\",\"agentName\":\"Claude primary\"}\n",
                "{\"type\":\"agent-name\",\"sessionId\":\"other\",\"agentName\":\"Wrong session\"}\n",
                "{\"type\":\"agent-name\",\"sessionId\":\"exact\",\"agentId\":\"worker\",\"agentName\":\"Wrong worker\",\"cwd\":\"/other/worker\"}\n",
            ),
        );
        let source_path = source.source_root.clone();
        let authority = SourceAuthority {
            sources: vec![source],
            codex_home: None,
            follow: None,
            roster_formats: Default::default(),
            provider_display_names: Default::default(),
        };
        let projected = super::super::super::load_session_catalog_with_sources(
            &store,
            &db,
            None,
            Some(&authority),
        )
        .unwrap();
        let row = &projected.sessions[0];
        assert_eq!(row.task_title.as_deref(), Some("Renamed Claude work"));
        assert_eq!(
            row.native_context.as_ref().unwrap().agent_name.as_deref(),
            Some("Claude primary")
        );
        assert_eq!(row.project_path.as_deref(), Some("/work/native"));
        assert_eq!(
            row.project_origin,
            Some(agenturm_ui::ProjectOrigin::NativeRecordedWorkspace)
        );

        let ledger = WorkspaceLedger::open(&db).unwrap();
        let saved = ledger
            .create_task(
                Some(&WorkspaceAnchor {
                    harness_id: ExtensionId::parse("harness.claude.main").unwrap(),
                    session_id: "exact".into(),
                    worker_id: None,
                    turn_id: None,
                }),
                "Operator title",
                "private note",
            )
            .unwrap();
        assert!(
            ledger
                .save_task_workspace_snapshot(
                    saved.id,
                    &WorkspaceGitSnapshot {
                        repository_root: "/operator/project".into(),
                        branch: None,
                        head_commit: None,
                        staged_changes: 0,
                        unstaged_changes: 0,
                        untracked_files: 0,
                        captured_at_unix_ns: 1,
                    }
                )
                .unwrap()
        );
        let current = super::super::super::load_session_catalog_with_sources(
            &store,
            &db,
            None,
            Some(&authority),
        )
        .unwrap();
        let row = &current.sessions[0];
        assert_eq!(row.task_title.as_deref(), Some("Operator title"));
        assert_eq!(row.project_path.as_deref(), Some("/operator/project"));
        assert_eq!(
            row.project_origin,
            Some(agenturm_ui::ProjectOrigin::OperatorTaskWorkspace)
        );
        let rewritten = fs::read_to_string(&source_path)
            .unwrap()
            .replace("Renamed Claude work", "Modified Claude work");
        fs::write(&source_path, rewritten).unwrap();
        let page = store.query_sessions(&SessionQuery::latest(20)).unwrap();
        assert!(load(Some(&store), &db, &page, Some(&authority)).is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn claude_file_history_prelude_requires_committed_identity_and_metadata() {
        let scratch = Scratch::new();
        let db = scratch.0.join("history.sqlite");
        let mut store = Store::open_collector(&db).unwrap();
        let prelude = concat!(
            r#"{"type":"file-history-snapshot","messageId":"snapshot-anchor","isSnapshotUpdate":false,"snapshot":{"messageId":"snapshot-anchor","trackedFileBackups":{"private-file":null}}}"#,
            "\n",
        );
        let user = concat!(
            r#"{"type":"user","sessionId":"exact","uuid":"different-id","cwd":"/work/verified","message":{"content":"Private prompt"}}"#,
            "\n",
        );
        let title = concat!(
            r#"{"type":"custom-title","sessionId":"exact","customTitle":"Explicit task title"}"#,
            "\n",
        );
        let source = seed(
            &mut store,
            scratch.0.join("prefixed.jsonl"),
            CLAUDE,
            "harness.claude.prefixed",
            "exact",
            &format!("{prelude}{user}{title}"),
        );
        let invalid_prelude = seed(
            &mut store,
            scratch.0.join("invalid.jsonl"),
            CLAUDE,
            "harness.claude.invalid",
            "exact",
            &format!(
                "{}{user}{title}",
                prelude.replacen(
                    r#""messageId":"snapshot-anchor""#,
                    r#""messageId":"different""#,
                    1
                ),
            ),
        );
        let path = source.source_root.clone();
        let authority = SourceAuthority {
            sources: vec![source, invalid_prelude],
            roster_formats: Default::default(),
            provider_display_names: Default::default(),
            codex_home: None,
            follow: None,
        };
        let page = store.query_sessions(&SessionQuery::latest(20)).unwrap();
        let projected = load(Some(&store), &db, &page, Some(&authority));
        assert_eq!(projected.len(), 1);
        let metadata = &projected[&key("harness.claude.prefixed", "exact")];
        assert_eq!(metadata.title.as_deref(), Some("Explicit task title"));
        assert_eq!(metadata.workspace.as_deref(), Some("/work/verified"));

        // Same physical first line, inode, and size. Changing row two's
        // workspace must still invalidate the entire context projection.
        fs::write(
            path,
            format!(
                "{prelude}{}{title}",
                user.replace("/work/verified", "/work/tampered")
            ),
        )
        .unwrap();
        assert!(load(Some(&store), &db, &page, Some(&authority)).is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn claude_ai_title_names_the_session_and_an_explicit_rename_wins() {
        let scratch = Scratch::new();
        let db = scratch.0.join("history.sqlite");
        let mut store = Store::open_collector(&db).unwrap();
        let user = concat!(
            r#"{"type":"user","sessionId":"exact","cwd":"/work/titled","message":{"content":"Private prompt"}}"#,
            "\n",
        );
        let ai = concat!(
            r#"{"type":"ai-title","sessionId":"exact","aiTitle":"Trace navigation latency"}"#,
            "\n",
        );
        let renamed = concat!(
            r#"{"type":"custom-title","sessionId":"exact","customTitle":"Agents column padding"}"#,
            "\n",
        );
        let ai_only = seed(
            &mut store,
            scratch.0.join("ai-title.jsonl"),
            CLAUDE,
            "harness.claude.ai",
            "exact",
            &format!("{user}{ai}"),
        );
        // The AI title may be rewritten after an explicit rename; the rename
        // still owns the displayed name.
        let renamed_after = seed(
            &mut store,
            scratch.0.join("renamed.jsonl"),
            CLAUDE,
            "harness.claude.renamed",
            "exact",
            &format!("{user}{renamed}{ai}"),
        );
        let authority = SourceAuthority {
            sources: vec![ai_only, renamed_after],
            codex_home: None,
            follow: None,
            roster_formats: Default::default(),
            provider_display_names: Default::default(),
        };
        let page = store.query_sessions(&SessionQuery::latest(20)).unwrap();
        let projected = load(Some(&store), &db, &page, Some(&authority));
        let title = |source: &str| projected[&key(source, "exact")].title.as_deref();
        assert_eq!(title("harness.claude.ai"), Some("Trace navigation latency"));
        assert_eq!(
            title("harness.claude.renamed"),
            Some("Agents column padding")
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn oversized_claude_history_keeps_authenticated_header_and_reports_partial_title_coverage() {
        let scratch = Scratch::new();
        let db = scratch.0.join("history.sqlite");
        let mut store = Store::open_collector(&db).unwrap();
        let body_line = format!(
            r#"{{"type":"assistant","sessionId":"exact","ignored":"{}"}}"#,
            "x".repeat(128 * 1024),
        );
        let mut transcript =
            String::from(r#"{"type":"user","sessionId":"exact","cwd":"/work/header-only"}"#);
        transcript.push('\n');
        while (transcript.len() as u64) <= MAX_CLAUDE_PREFIX {
            transcript.push_str(&body_line);
            transcript.push('\n');
        }
        transcript.push_str(
            r#"{"type":"custom-title","sessionId":"exact","customTitle":"Outside scan"}"#,
        );
        transcript.push('\n');
        let source = seed(
            &mut store,
            scratch.0.join("large.jsonl"),
            CLAUDE,
            "harness.claude.large",
            "exact",
            &transcript,
        );
        let authority = SourceAuthority {
            sources: vec![source],
            codex_home: None,
            follow: None,
            roster_formats: Default::default(),
            provider_display_names: Default::default(),
        };
        let catalog = super::super::super::load_session_catalog_with_sources(
            &store,
            &db,
            None,
            Some(&authority),
        )
        .unwrap();
        assert_eq!(
            catalog.sessions[0].project_path.as_deref(),
            Some("/work/header-only")
        );
        assert!(catalog.sessions[0].task_title.is_none());
        assert!(
            catalog
                .notice
                .as_deref()
                .unwrap()
                .contains("Native title coverage is partial")
        );
    }

    fn kiro_source(
        store: &mut Store,
        path: PathBuf,
        source_id: &str,
        session: &str,
        worker: Option<&str>,
    ) -> AuthorizedSource {
        let transcript = fs::read_to_string(&path).unwrap();
        let stamp = fs::metadata(&path).unwrap();
        let header_end = transcript
            .as_bytes()
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(transcript.len(), |index| index + 1);
        let header_digest = hash(&transcript.as_bytes()[..header_end]);
        let path_hash = hash(path.to_str().unwrap().as_bytes())[..16].to_owned();
        let checkpoint = worker.map_or_else(
            || format!("k2:{path_hash}:0:::0::0:"),
            |worker| format!("k2:{path_hash}:1:{worker}::0::0:"),
        );
        let generation =
            hash(format!("{}:{}:{}", stamp.dev(), stamp.ino(), header_digest).as_bytes());
        let cursor = format!(
            "v2:{}:{}:{}:{}:{}:{}:{}",
            stamp.dev(),
            stamp.ino(),
            transcript.len(),
            hash(transcript.as_bytes()),
            header_digest,
            generation,
            checkpoint,
        );
        let name = ExtensionId::parse(source_id).unwrap();
        let observations = match worker {
            Some(worker) => vec![
                Observation {
                    harness_id: name.clone(),
                    event_id: "explicit-session".into(),
                    revision: 0,
                    identity: ObservationIdentity::session(session),
                    observed_at_unix_ns: 1000,
                    kind: ObservationKind::Relationship {
                        relationship_kind: agenturm_kernel::RelationshipKind::Delegated,
                        parent_session_id: "parent-fixture".into(),
                    },
                },
                Observation {
                    harness_id: name,
                    event_id: "worker-lifecycle".into(),
                    revision: 0,
                    identity: ObservationIdentity {
                        worker_id: Some(worker.into()),
                        turn_id: Some("turn-fixture".into()),
                        ..ObservationIdentity::session(session)
                    },
                    observed_at_unix_ns: 1001,
                    kind: ObservationKind::Lifecycle {
                        state: "running".into(),
                        reason_code: None,
                    },
                },
            ],
            None => vec![Observation {
                harness_id: name,
                event_id: "explicit-session".into(),
                revision: 0,
                identity: ObservationIdentity::session(session),
                observed_at_unix_ns: 1000,
                kind: ObservationKind::SessionStarted,
            }],
        };
        let batch =
            ObservationBatch::from_observations(source_id, None, &cursor, &observations).unwrap();
        store.commit_batch(&batch).unwrap();
        AuthorizedSource {
            source_id: source_id.into(),
            plugin_id: "example.rust-kiro-harness".into(),
            source_root: path,
        }
    }

    fn opencode_source(store: &mut Store, fixture: &p003::FixtureRoot) -> AuthorizedSource {
        let path = fixture.source_root("opencode");
        let source_id = "harness.opencode";
        let batch = agenturm_opencode_harness::poll(&path, source_id, "", 256, 1_048_576).unwrap();
        let cursor = batch["cursor"].as_str().unwrap().to_owned();
        let records = batch["records"].as_array().unwrap();
        let name = ExtensionId::parse(source_id).unwrap();
        let mut observations = Vec::new();
        for session in [p003::OPENCODE_SESSION, p003::OPENCODE_UNNAMED_SESSION] {
            let record = records
                .iter()
                .find(|record| {
                    record["kind"] == "lifecycle"
                        && record["identity"]["session_id"].as_str() == Some(session)
                })
                .unwrap_or_else(|| panic!("missing OpenCode lifecycle for {session}"));
            let observed_at_unix_ns = record["time_ns"]
                .as_u64()
                .or_else(|| {
                    record["time_ns"]
                        .as_str()
                        .and_then(|text| text.parse().ok())
                })
                .filter(|value| *value > 0)
                .unwrap_or(1);
            observations.push(Observation {
                harness_id: name.clone(),
                event_id: record["event_id"].as_str().unwrap().to_owned(),
                revision: record["revision"].as_u64().unwrap() as u32,
                identity: ObservationIdentity::session(session),
                observed_at_unix_ns,
                kind: ObservationKind::Lifecycle {
                    state: "running".into(),
                    reason_code: Some("fixture_opencode".into()),
                },
            });
        }
        let admitted =
            ObservationBatch::from_observations(source_id, None, &cursor, &observations).unwrap();
        store.commit_batch(&admitted).unwrap();
        AuthorizedSource {
            source_id: source_id.into(),
            plugin_id: p003::OPENCODE_PLUGIN_ID.into(),
            source_root: path,
        }
    }

    #[test]
    fn p003_all_five_providers_compose_through_registered_catalog_path() {
        let fixture = p003::FixtureRoot::build();
        let db = fixture.history_db();
        let mut writer = Store::open_collector(&db).unwrap();
        let workspace = fixture.workspace().to_string_lossy().into_owned();
        let read = |provider: &str| fs::read_to_string(fixture.source_root(provider)).unwrap();

        let codex = seed(
            &mut writer,
            fixture.source_root("codex"),
            p003::CODEX_PLUGIN_ID,
            "harness.codex",
            p003::CODEX_SESSION,
            &read("codex"),
        );
        let claude = seed(
            &mut writer,
            fixture.source_root("claude"),
            p003::CLAUDE_PLUGIN_ID,
            "harness.claude",
            p003::CLAUDE_SESSION,
            &read("claude"),
        );
        let pi = seed(
            &mut writer,
            fixture.source_root("pi"),
            p003::PI_PLUGIN_ID,
            "harness.pi",
            p003::PI_SESSION,
            &read("pi"),
        );
        let pi_unnamed = seed(
            &mut writer,
            fixture.pi_unnamed_root(),
            p003::PI_PLUGIN_ID,
            "harness.pi.unnamed",
            p003::PI_UNNAMED_SESSION,
            &fs::read_to_string(fixture.pi_unnamed_root()).unwrap(),
        );
        let kiro_parent = kiro_source(
            &mut writer,
            fixture.source_root("kiro"),
            "harness.kiro",
            p003::KIRO_SESSION,
            None,
        );
        let kiro_worker = kiro_source(
            &mut writer,
            fixture.kiro_worker_root(),
            "harness.kiro.worker",
            p003::KIRO_WORKER,
            Some(p003::KIRO_WORKER),
        );
        let opencode = opencode_source(&mut writer, &fixture);
        let no_cwd_path = fixture.root().join("no-cwd.jsonl");
        let no_cwd = seed(
            &mut writer,
            no_cwd_path,
            p003::PI_PLUGIN_ID,
            "harness.pi.nocwd",
            "no-cwd",
            "{\"type\":\"session\",\"id\":\"no-cwd\",\"sessionId\":\"no-cwd\"}\n",
        );
        drop(writer);

        let store = Store::open_read_only(&db).unwrap();
        let authority = SourceAuthority {
            sources: vec![
                codex,
                claude,
                pi,
                pi_unnamed,
                kiro_parent,
                kiro_worker,
                opencode,
                no_cwd,
            ],
            codex_home: Some(fixture.home().join(".codex")),
            follow: None,
            provider_display_names: Default::default(),
            roster_formats: Default::default(),
        };
        let catalog =
            crate::load_session_catalog_with_sources(&store, &db, None, Some(&authority)).unwrap();
        let row = |source: &str, session: &str| {
            catalog
                .sessions
                .iter()
                .find(|row| row.harness_id == source && row.session_id == session)
                .unwrap_or_else(|| panic!("missing catalog row {source}/{session}"))
        };
        let codex_row = row("harness.codex", p003::CODEX_SESSION);
        assert_eq!(codex_row.task_title.as_deref(), Some(p003::CODEX_TITLE));
        assert_eq!(codex_row.project_path.as_deref(), Some(workspace.as_str()));
        assert_eq!(
            codex_row.project_origin,
            Some(agenturm_ui::ProjectOrigin::NativeRecordedWorkspace)
        );
        assert_eq!(
            codex_row
                .native_context
                .as_deref()
                .and_then(|c| c.model_provider.as_deref()),
            Some("fixture-provider")
        );
        let claude_row = row("harness.claude", p003::CLAUDE_SESSION);
        assert_eq!(claude_row.task_title.as_deref(), Some(p003::CLAUDE_TITLE));
        assert_eq!(claude_row.project_path.as_deref(), Some(workspace.as_str()));
        assert_eq!(
            row("harness.pi", p003::PI_SESSION).task_title.as_deref(),
            Some(p003::PI_TITLE)
        );
        assert_eq!(
            row("harness.opencode", p003::OPENCODE_SESSION)
                .task_title
                .as_deref(),
            Some(p003::OPENCODE_TITLE)
        );
        // Unnamed rows keep their verified workspace but invent no title.
        for (source, session) in [
            ("harness.pi.unnamed", p003::PI_UNNAMED_SESSION),
            ("harness.opencode", p003::OPENCODE_UNNAMED_SESSION),
        ] {
            let unnamed = row(source, session);
            assert!(unnamed.task_title.is_none(), "{source}/{session}");
            assert_eq!(unnamed.project_path.as_deref(), Some(workspace.as_str()));
        }
        // Kiro has no supported title/project metadata: stable identity
        // fallback only, never an invented label or workspace.
        for (source, session) in [
            ("harness.kiro", p003::KIRO_SESSION),
            ("harness.kiro.worker", p003::KIRO_WORKER),
        ] {
            let kiro = row(source, session);
            assert!(kiro.task_title.is_none());
            assert!(kiro.project_path.is_none());
            assert!(kiro.native_context.is_none());
        }
        // Missing recorded cwd is absent, not the process current directory.
        let missing = row("harness.pi.nocwd", "no-cwd");
        assert!(missing.task_title.is_none());
        assert!(missing.project_path.is_none());
        assert_ne!(
            missing.project_path.as_deref(),
            std::env::current_dir()
                .ok()
                .as_deref()
                .and_then(|path| path.to_str())
        );
        for entry in &catalog.sessions {
            let rendered = format!(
                "{:?} {:?} {:?}",
                entry.task_title,
                entry.project_path,
                entry.native_context.as_deref()
            );
            for fixture_provider in fixture.providers() {
                assert!(
                    !rendered.contains(fixture_provider.sentinel),
                    "{} leaked prompt sentinel",
                    fixture_provider.provider
                );
            }
        }
    }

    #[test]
    fn stale_source_and_worker_conflict_never_borrow_native_labels() {
        let fixture = p003::FixtureRoot::build();
        let db = fixture.history_db();
        let mut writer = Store::open_collector(&db).unwrap();
        let workspace = fixture.workspace().to_string_lossy().into_owned();
        let pi_source = seed(
            &mut writer,
            fixture.source_root("pi"),
            p003::PI_PLUGIN_ID,
            "harness.pi",
            p003::PI_SESSION,
            &fs::read_to_string(fixture.source_root("pi")).unwrap(),
        );
        let conflict_path = fixture.root().join("worker-borrow.jsonl");
        let conflict_transcript = format!(
            "{}\n{}\n",
            serde_json::json!({
                "type": "user",
                "sessionId": "borrow-session",
                "cwd": workspace,
                "message": {"role": "user", "content": "private prompt"},
            }),
            serde_json::json!({
                "type": "custom-title",
                "sessionId": "borrow-session",
                "customTitle": "Parent-only label",
            })
        );
        let conflict_source = seed_with_worker(
            &mut writer,
            conflict_path,
            p003::CLAUDE_PLUGIN_ID,
            "harness.claude.borrow",
            "borrow-session",
            Some("child-worker"),
            &conflict_transcript,
        );
        drop(writer);
        let store = Store::open_read_only(&db).unwrap();
        let authority = SourceAuthority {
            sources: vec![pi_source, conflict_source],
            codex_home: None,
            follow: None,
            provider_display_names: Default::default(),
            roster_formats: Default::default(),
        };
        let first =
            crate::load_session_catalog_with_sources(&store, &db, None, Some(&authority)).unwrap();
        let pi_row = first
            .sessions
            .iter()
            .find(|row| row.harness_id == "harness.pi")
            .unwrap();
        assert_eq!(pi_row.task_title.as_deref(), Some(p003::PI_TITLE));
        let worker_row = first
            .sessions
            .iter()
            .find(|row| row.harness_id == "harness.claude.borrow")
            .unwrap();
        assert_eq!(worker_row.worker_id.as_deref(), Some("child-worker"));
        assert!(worker_row.task_title.is_none());
        assert!(worker_row.project_path.is_none());
        assert!(worker_row.native_context.is_none());

        // Same-length committed source mutation invalidates native context on
        // the next read while unrelated rows remain labeled.
        let path = fixture.source_root("pi");
        let original = fs::read(&path).unwrap();
        let needle = p003::PI_TITLE.as_bytes();
        let at = original
            .windows(needle.len())
            .position(|window| window == needle)
            .unwrap();
        let mut mutated = original.clone();
        mutated[at + needle.len() - 1] = b'!';
        assert_eq!(mutated.len(), original.len());
        fs::write(&path, mutated).unwrap();
        let second =
            crate::load_session_catalog_with_sources(&store, &db, None, Some(&authority)).unwrap();
        let mutated_row = second
            .sessions
            .iter()
            .find(|row| row.harness_id == "harness.pi")
            .unwrap();
        assert!(mutated_row.task_title.is_none());
        assert!(mutated_row.project_path.is_none());
        assert!(
            second
                .sessions
                .iter()
                .find(|row| row.harness_id == "harness.claude.borrow")
                .unwrap()
                .task_title
                .is_none()
        );
    }

    #[test]
    fn conflicting_saved_workspace_falls_back_to_native_and_operator_title_wins() {
        let fixture = p003::FixtureRoot::build();
        let db = fixture.history_db();
        let mut writer = Store::open_collector(&db).unwrap();
        let pi_source = seed(
            &mut writer,
            fixture.source_root("pi"),
            p003::PI_PLUGIN_ID,
            "harness.pi",
            p003::PI_SESSION,
            &fs::read_to_string(fixture.source_root("pi")).unwrap(),
        );
        drop(writer);
        let snapshot = {
            let store = Store::open_read_only(&db).unwrap();
            store
                .query_sessions(&SessionQuery::latest(10))
                .unwrap()
                .snapshot_id
        };
        let ledger = WorkspaceLedger::open(&db).unwrap();
        let anchor = WorkspaceAnchor {
            harness_id: ExtensionId::parse("harness.pi").unwrap(),
            session_id: p003::PI_SESSION.into(),
            worker_id: None,
            turn_id: None,
        };
        let save = |root: &str| {
            let task = ledger
                .create_task(Some(&anchor), "Operator title", "private note")
                .unwrap();
            assert!(
                ledger
                    .save_task_workspace_snapshot(
                        task.id,
                        &WorkspaceGitSnapshot {
                            repository_root: root.into(),
                            branch: None,
                            head_commit: None,
                            staged_changes: 0,
                            unstaged_changes: 0,
                            untracked_files: 0,
                            captured_at_unix_ns: 1,
                        },
                    )
                    .unwrap()
            );
        };
        save("/work/conflict-one");
        save("/work/conflict-two");
        let store = Store::open_read_only(&db).unwrap();
        let authority = SourceAuthority {
            sources: vec![pi_source],
            codex_home: None,
            follow: None,
            provider_display_names: Default::default(),
            roster_formats: Default::default(),
        };
        let catalog =
            crate::load_session_catalog_with_sources(&store, &db, None, Some(&authority)).unwrap();
        let row = catalog
            .sessions
            .iter()
            .find(|row| row.harness_id == "harness.pi")
            .unwrap();
        // Operator task titles remain session-scoped and unambiguous; the
        // conflicting saved workspace yields to the verified native cwd.
        assert_eq!(row.task_title.as_deref(), Some("Operator title"));
        assert_eq!(
            row.project_path.as_deref(),
            Some(fixture.workspace().to_string_lossy().as_ref())
        );
        assert_eq!(
            row.project_origin,
            Some(agenturm_ui::ProjectOrigin::NativeRecordedWorkspace)
        );
        let _ = snapshot;
    }

    #[test]
    fn codex_page_projection_revalidates_source_state_and_index_at_delivery() {
        let fixture = p003::FixtureRoot::build();
        let db = fixture.history_db();
        let mut writer = Store::open_collector(&db).unwrap();
        let source = seed(
            &mut writer,
            fixture.source_root("codex"),
            p003::CODEX_PLUGIN_ID,
            "harness.codex",
            p003::CODEX_SESSION,
            &fs::read_to_string(fixture.source_root("codex")).unwrap(),
        );
        drop(writer);
        let store = Store::open_read_only(&db).unwrap();
        let page = store.query_sessions(&SessionQuery::latest(10)).unwrap();
        let authority = SourceAuthority {
            sources: vec![source.clone()],
            codex_home: Some(fixture.home().join(".codex")),
            follow: None,
            provider_display_names: Default::default(),
            roster_formats: Default::default(),
        };
        let owner = SessionKey::new(
            ExtensionId::parse("harness.codex").unwrap(),
            p003::CODEX_SESSION,
            None,
        );
        let collect = |store: &Store| {
            let (groups, pages) = registered::collect_contexts(
                store,
                &page,
                &authority,
                std::slice::from_ref(&source),
            );
            assert!(groups.is_empty());
            (pages, owner.clone())
        };
        let deliver = |pages: Vec<Box<dyn registered::PageRevalidator>>,
                       store: &Store|
         -> BTreeMap<SessionKey, NativeContext> {
            let mut out = BTreeMap::new();
            for page in pages {
                page.deliver(store, &mut out);
            }
            out
        };

        // Index-only title: remove state title/name before collection, then
        // mutate the index before delivery. State/header stay verified while
        // the stale index rename is withheld.
        {
            let state =
                rusqlite::Connection::open(fixture.home().join(".codex/state_5.sqlite")).unwrap();
            state
                .execute("UPDATE threads SET name=NULL, title=NULL", [])
                .unwrap();
        }
        let store = Store::open_read_only(&db).unwrap();
        let (pages, owner_key) = collect(&store);
        let delivered = deliver(pages, &store);
        assert_eq!(
            delivered[&owner_key].title.as_deref(),
            Some("Codex index title")
        );
        let (pages, owner_key) = collect(&store);
        let index_path = fixture.home().join(".codex/session_index.jsonl");
        let mut index = fs::OpenOptions::new()
            .append(true)
            .open(&index_path)
            .unwrap();
        use std::io::Write as _;
        index
            .write_all(
                b"{\"id\":\"shared-session-003\",\"thread_name\":\"Mutated index\",\"updated_at\":\"2026-11-21T00:00:00Z\"}\n",
            )
            .unwrap();
        drop(index);
        let delivered = deliver(pages, &store);
        let context = &delivered[&owner_key];
        assert!(context.title.is_none(), "stale index title must be dropped");
        assert_eq!(
            context.workspace.as_deref(),
            Some(fixture.workspace().to_string_lossy().as_ref())
        );

        // State mutation before delivery invalidates the state proof while
        // the verified header workspace remains available.
        let (pages, owner_key) = collect(&store);
        let state =
            rusqlite::Connection::open(fixture.home().join(".codex/state_5.sqlite")).unwrap();
        state
            .execute(
                "UPDATE threads SET name='Stale state title', title=NULL, cwd='/work/stale'",
                [],
            )
            .unwrap();
        drop(state);
        let delivered = deliver(pages, &store);
        let context = &delivered[&owner_key];
        assert_ne!(context.title.as_deref(), Some("Stale state title"));
        assert_eq!(
            context.workspace.as_deref(),
            Some(fixture.workspace().to_string_lossy().as_ref())
        );

        // Source replacement before delivery refuses the exact header proof.
        let source_path = fixture.source_root("codex");
        let bytes = fs::read(&source_path).unwrap();
        let (pages, owner_key) = collect(&store);
        fs::rename(&source_path, fixture.root().join("codex-old.jsonl")).unwrap();
        fs::write(&source_path, bytes).unwrap();
        let delivered = deliver(pages, &store);
        assert!(!delivered.contains_key(&owner_key));
    }

    #[test]
    fn native_labels_truncate_without_cutting_a_grapheme_and_paths_reject_control_text() {
        let long = "界e\u{301}".repeat(70);
        let title = label(Some(&long)).unwrap();
        assert!(title.len() <= 256 && title.ends_with('…'));
        assert!(long.starts_with(title.trim_end_matches('…')));
        assert!(label(Some("bad\x1b[31m")).is_none());
        assert!(workspace(Some("/../path")).is_none());
        assert!(workspace(Some("/work/unsafe\u{202e}")).is_none());
    }
}
