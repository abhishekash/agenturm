use agenturm_kernel::{
    ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationStore,
};
use agenturm_store::{Store, WorkspaceAnchor, WorkspaceLedger};
use serde_json::Value;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(unix)]
#[path = "support/cockpit_pty.rs"]
mod cockpit_pty;

#[test]
fn attention_cli_reopens_seen_state_and_watches_only_changes() {
    let scratch = Scratch::new();
    let database = scratch.0.join("history.sqlite");
    let workspace = scratch.0.join("history.sqlite.workspace.sqlite");
    let source_id = ExtensionId::parse("harness.codex").unwrap();
    let mut writer = Store::open(&database).unwrap();
    let pending = lifecycle(
        &source_id,
        "request",
        "paused",
        Some("codex_approval_request"),
        1,
    );
    ObservationStore::commit(&mut writer, source_id.as_str(), None, "first", &[pending]).unwrap();

    // The old request is outside the bounded compatibility scan, but a ready
    // index must still report it and follow its seen/retired transitions.
    let noise = ExtensionId::parse("harness.noise").unwrap();
    let mut previous = None;
    for (batch, range) in [0..1000, 1000..2000, 2000..3000, 3000..4000, 4000..5001]
        .into_iter()
        .enumerate()
    {
        let rows = range
            .map(|i| Observation {
                harness_id: noise.clone(),
                event_id: format!("noise-{i}"),
                revision: 0,
                identity: ObservationIdentity::session("unrelated"),
                observed_at_unix_ns: 100 + i,
                kind: ObservationKind::SessionStarted,
            })
            .collect::<Vec<_>>();
        let cursor = batch.to_string();
        ObservationStore::commit(
            &mut writer,
            noise.as_str(),
            previous.as_deref(),
            &cursor,
            &rows,
        )
        .unwrap();
        previous = Some(cursor);
    }

    let status = snapshot(&database, &["status"]);
    assert_eq!(status["type"], "snapshot");
    assert_eq!(status["schema_version"], 1);
    assert_eq!(status["partial"], false);
    assert_eq!(
        status["pending"][0]["reason_code"],
        "codex_approval_request"
    );
    assert_eq!(status["pending"][0]["turn_id"], "turn");
    assert_eq!(status["pending"][0]["seen"], false);
    assert_eq!(snapshot(&database, &["watch", "--once"]), status);
    assert!(!workspace.exists());

    let mut watcher = attention(
        &database,
        &["watch", "--interval-ms", "100", "--max-polls", "20"],
    )
    .stdout(Stdio::piped())
    .spawn()
    .unwrap();
    let mut output = BufReader::new(watcher.stdout.take().unwrap());
    assert_eq!(next_json(&mut output), status);

    // Allow more than one unchanged poll before the first real update.
    std::thread::sleep(Duration::from_millis(220));
    let anchor = WorkspaceAnchor {
        harness_id: source_id.clone(),
        session_id: "session".into(),
        worker_id: None,
        turn_id: Some("turn".into()),
    };
    let ledger = WorkspaceLedger::open(&database).unwrap();
    ledger.mark_request_seen(&anchor, "request", 0).unwrap();
    let seen = next_json(&mut output);
    assert_eq!(seen["type"], "change");
    assert_eq!(seen["pending"][0]["seen"], true);
    assert_eq!(seen["pending"][0]["event_id"], "request");
    let reopened = snapshot(&database, &["status"]);
    assert_eq!(reopened["pending"], seen["pending"]);

    let completed = lifecycle(&source_id, "completed", "completed", None, 2);
    ObservationStore::commit(
        &mut writer,
        source_id.as_str(),
        Some("first"),
        "second",
        &[completed],
    )
    .unwrap();
    let changed = next_json(&mut output);
    assert_eq!(changed["type"], "change");
    assert!(changed["pending"].as_array().unwrap().is_empty());
    let mut tail = String::new();
    assert_eq!(output.read_line(&mut tail).unwrap(), 0);
    assert!(watcher.wait().unwrap().success());
    assert_eq!(
        snapshot(&database, &["status"])["pending"],
        changed["pending"]
    );
}

#[test]
fn codex_approval_and_kiro_input_resolve_by_runtime_and_replay_cleanly() {
    let scratch = Scratch::new();
    let database = scratch.0.join("demo-history.sqlite");
    let fixtures = [
        ("harness.codex", "codex-session", "codex_approval_request"),
        ("harness.kiro", "kiro-session", "kiro_interaction_pending"),
    ];
    let mut writer = Store::open(&database).unwrap();
    for (source_name, session, reason) in fixtures {
        let source = ExtensionId::parse(source_name).unwrap();
        let mut requested = lifecycle(&source, "request", "paused", Some(reason), 10);
        requested.identity.session_id = Some(session.into());
        ObservationStore::commit(
            &mut writer,
            source.as_str(),
            None,
            "requested",
            &[requested],
        )
        .unwrap();
    }
    let quiet_source = ExtensionId::parse("harness.codex").unwrap();
    let mut quiet = lifecycle(&quiet_source, "quiet-active", "running", None, 11);
    quiet.identity.session_id = Some("quiet-session".into());
    ObservationStore::commit(
        &mut writer,
        quiet_source.as_str(),
        Some("requested"),
        "quiet-active",
        &[quiet],
    )
    .unwrap();

    let initial = snapshot(&database, &["status"]);
    assert_eq!(initial["pending"].as_array().unwrap().len(), 2);
    let codex = initial["pending"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["source_id"] == "harness.codex")
        .unwrap();
    assert_eq!(codex["reason_code"], "codex_approval_request");
    assert_eq!(codex["session_id"], "codex-session");
    let kiro = initial["pending"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["source_id"] == "harness.kiro")
        .unwrap();
    assert_eq!(kiro["reason_code"], "kiro_interaction_pending");
    assert_eq!(kiro["session_id"], "kiro-session");
    let summary = Command::new(env!("CARGO_BIN_EXE_agenturm"))
        .args(["cockpit", "--once", "--json", "--db"])
        .arg(&database)
        .output()
        .unwrap();
    assert!(summary.status.success());
    let sessions: Value = serde_json::from_slice(&summary.stdout).unwrap();
    assert!(sessions["sessions"].as_array().unwrap().iter().any(|row| {
        row["session_id"] == "quiet-session" && row["lifecycle"]["state"] == "running"
    }));

    // A fresh Store and a fresh CLI process replay the same isolated history.
    drop(writer);
    assert_eq!(
        snapshot(&database, &["status"])["pending"],
        initial["pending"]
    );

    for (resolved_index, (source_name, session, reason)) in fixtures.into_iter().enumerate() {
        let source = ExtensionId::parse(source_name).unwrap();
        let mut resolved = lifecycle(&source, "resolved", "completed", None, 20);
        resolved.identity.session_id = Some(session.into());
        let mut writer = Store::open(&database).unwrap();
        ObservationStore::commit(
            &mut writer,
            source.as_str(),
            Some(if source_name == "harness.codex" {
                "quiet-active"
            } else {
                "requested"
            }),
            "resolved",
            &[resolved],
        )
        .unwrap();
        drop(writer);
        let after_resolution = snapshot(&database, &["status"]);
        assert!(
            !after_resolution["pending"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["source_id"] == source_name && row["reason_code"] == reason),
            "resolution for {source_name} clears only its own request"
        );
        assert_eq!(
            after_resolution["pending"].as_array().unwrap().len(),
            1 - resolved_index
        );
        let replay = snapshot(&database, &["watch", "--once"]);
        assert_eq!(replay["pending"], after_resolution["pending"]);
    }
    let final_state = snapshot(&database, &["status"]);
    assert!(final_state["pending"].as_array().unwrap().is_empty());
    assert!(
        !database.with_extension("sqlite.workspace.sqlite").exists(),
        "the validation never writes the user's workspace history"
    );
}

mod observability_demo {
    use super::*;
    use agenturm_kernel::native_review::{NativeRequest, NativeRequestKind, NativeRequestState};
    use agenturm_kernel::permission::{
        PermissionDecision, PermissionDecisionKind, PermissionOrigin, PermissionScope,
    };
    use agenturm_kernel::{ObservationQuery, RelationshipKind, pi_file_change};
    use agenturm_store::{SessionQuery, WorkspaceGitSnapshot};
    use serde_json::json;

    const MINUTE: u64 = 60_000_000_000;
    const COMMAND: &str = "cargo test -p billing";
    const ROUTES: &str = "src/routes.rs";
    const README: &str = "README.md";
    const CODEX: &str = "harness.codex.2ac379be614865d30f98bade9b77d921";
    const KIRO: &str = "harness.kiro.194ca796ce4a08fbbf4dc95c465abc4a";
    const OTHER_KIRO: &str = "harness.kiro.0a698baac103741c4b779cea221493e3";
    const PI: &str = "harness.pi.4bfe167b16c9a0ed67a44e4aa357b81f";
    const CLAUDE: &str = "harness.claude.7352d21d51cd97afeb8868f1dad01b77";

    #[derive(Clone, Copy)]
    enum Scenario {
        Full,
        MetadataOnly,
        ConcurrentRequests,
        DuplicateWorkers,
    }

    struct Owner {
        source: ExtensionId,
        identity: ObservationIdentity,
    }

    impl Owner {
        fn new(source: &str, key: u64, worker: bool) -> Self {
            let mut identity = ObservationIdentity::session(opaque(key));
            identity.turn_id = Some(opaque(key + 1));
            identity.worker_id = worker.then(|| opaque(key + 2));
            Self {
                source: ExtensionId::parse(source).unwrap(),
                identity,
            }
        }

        fn event(&self, key: u64, at: u64, kind: ObservationKind) -> Observation {
            Observation {
                harness_id: self.source.clone(),
                event_id: opaque(key),
                revision: 0,
                identity: self.identity.clone(),
                observed_at_unix_ns: at,
                kind,
            }
        }

        fn lifecycle(&self, key: u64, at: u64, state: &str, reason: Option<&str>) -> Observation {
            let mut event = lifecycle(&self.source, &opaque(key), state, reason, at);
            event.identity = self.identity.clone();
            event
        }

        fn turn(&self, store: &Store) -> Vec<Observation> {
            store
                .query_worker_turn_observations(
                    &ObservationQuery {
                        harness_id: Some(self.source.as_str().into()),
                        session_id: self.identity.session_id.clone(),
                        ..ObservationQuery::latest(32)
                    },
                    self.identity.turn_id.as_deref().unwrap(),
                    self.identity.worker_id.as_deref(),
                )
                .unwrap()
                .observations
        }

        fn label(&self, database: &Path, project: &str, title: &str, at: u64) {
            let ledger = WorkspaceLedger::open(database).unwrap();
            let task = ledger
                .create_task(
                    Some(&WorkspaceAnchor {
                        harness_id: self.source.clone(),
                        session_id: self.identity.session_id.clone().unwrap(),
                        worker_id: None,
                        turn_id: None,
                    }),
                    title,
                    "",
                )
                .unwrap();
            assert!(
                ledger
                    .save_task_workspace_snapshot(
                        task.id,
                        &WorkspaceGitSnapshot {
                            repository_root: database
                                .with_file_name(project)
                                .to_str()
                                .unwrap()
                                .into(),
                            branch: None,
                            head_commit: None,
                            staged_changes: 0,
                            unstaged_changes: 0,
                            untracked_files: 0,
                            captured_at_unix_ns: at,
                        },
                    )
                    .unwrap()
            );
        }
    }

    struct Demo {
        at: u64,
        invoice: Owner,
        release: Owner,
        changelog: Owner,
        routes: Owner,
        install: Owner,
        approval: Observation,
        // Native detail is test data, not part of the content-free request,
        // tool or file-change contracts. A later test can supply it at reveal.
        native_details: Vec<(Observation, Value)>,
    }

    impl Demo {
        fn seed(store: &mut Store, database: &Path, at: u64, scenario: Scenario) -> Self {
            let invoice = Owner::new(CODEX, 100, false);
            let release = Owner::new(KIRO, 200, false);
            let changelog = Owner::new(KIRO, 210, true);
            let routes = Owner::new(PI, 300, false);
            let install = Owner::new(CLAUDE, 400, false);
            let approval_at = at - 4 * MINUTE;
            let approval = request(
                &invoice,
                1000,
                1001,
                approval_at,
                NativeRequestKind::Approval,
            );
            let mut codex = vec![
                invoice.lifecycle(1002, approval_at, "paused", None),
                approval.clone(),
            ];
            if matches!(scenario, Scenario::ConcurrentRequests) {
                // Same exact owner/turn, but a separate request, event and operation.
                codex.push(request(
                    &invoice,
                    1003,
                    1004,
                    approval_at + 1,
                    NativeRequestKind::Approval,
                ));
            }
            commit(store, &invoice, 1010, &codex);
            invoice.label(database, "billing", "Invoice rounding", at);

            Self::seed_worker(store, database, &release, &changelog, 2000, at - MINUTE);
            release.label(database, "cli", "Release notes", at);
            if matches!(scenario, Scenario::DuplicateWorkers) {
                let other_parent = Owner::new(OTHER_KIRO, 220, false);
                let other_worker = Owner::new(OTHER_KIRO, 230, true);
                Self::seed_worker(
                    store,
                    database,
                    &other_parent,
                    &other_worker,
                    2010,
                    at - MINUTE + 1,
                );
                other_parent.label(database, "cli", "Upgrade notes", at);
            }

            let mut check = routes.event(
                3000,
                at - 3 * MINUTE,
                ObservationKind::Check {
                    category: "test".into(),
                    result: "passed".into(),
                },
            );
            check.identity.operation_id = Some(opaque(3001));
            let edit_args = json!({"path": ROUTES, "oldText": "old route", "newText": "new route"});
            let mut edit = routes.event(
                3002,
                at - 2 * MINUTE,
                ObservationKind::FileChange(pi_file_change("edit", Some(&edit_args)).unwrap()),
            );
            edit.identity.operation_id = Some(opaque(3003));
            commit(
                store,
                &routes,
                3010,
                &[
                    check,
                    edit.clone(),
                    routes.lifecycle(3004, at - MINUTE, "completed", None),
                ],
            );
            routes.label(database, "web", "Route cleanup", at);

            let mut read = install.event(
                4000,
                at,
                ObservationKind::Tool {
                    category: "file".into(),
                    result: "started".into(),
                    operation: None,
                },
            );
            read.identity.operation_id = Some(opaque(4001));
            commit(
                store,
                &install,
                4010,
                &[
                    install.lifecycle(4002, at - MINUTE, "running", None),
                    read.clone(),
                ],
            );
            install.label(database, "docs", "Install guide", at);

            let mut native_details = vec![
                (edit, edit_args),
                (read, json!({"name": "Read", "file_path": README})),
            ];
            if !matches!(scenario, Scenario::MetadataOnly) {
                native_details.push((approval.clone(), json!({"command": COMMAND})));
            }
            Self {
                at,
                invoice,
                release,
                changelog,
                routes,
                install,
                approval,
                native_details,
            }
        }

        fn seed_worker(
            store: &mut Store,
            database: &Path,
            parent: &Owner,
            worker: &Owner,
            key: u64,
            at: u64,
        ) {
            let mut relation = worker.event(
                key,
                at - MINUTE,
                ObservationKind::Relationship {
                    relationship_kind: RelationshipKind::Delegated,
                    parent_session_id: parent.identity.session_id.clone().unwrap(),
                },
            );
            relation.identity =
                ObservationIdentity::session(worker.identity.session_id.clone().unwrap());
            let mut started = parent.event(key + 1, at - MINUTE, ObservationKind::SessionStarted);
            started.identity.turn_id = None;
            commit(
                store,
                worker,
                key + 5,
                &[
                    started,
                    relation,
                    worker.lifecycle(key + 2, at, "paused", None),
                    request(worker, key + 3, key + 4, at, NativeRequestKind::UserInput),
                ],
            );
            worker.label(database, "cli", "Changelog", at);
        }

        fn detail(&self, event: &Observation) -> Option<&Value> {
            self.native_details
                .iter()
                .find_map(|(key, detail)| (key == event).then_some(detail))
        }

        fn allow_once_and_resume(&self, store: &mut Store) {
            let ObservationKind::NativeRequest(request) = &self.approval.kind else {
                unreachable!()
            };
            let mut decision = self.invoice.event(
                1020,
                self.at + 1,
                ObservationKind::PermissionDecision(PermissionDecision {
                    request_id: Some(request.request_id.clone()),
                    decision: PermissionDecisionKind::Allowed,
                    capability: "shell".into(),
                    target: self.detail(&self.approval).unwrap()["command"]
                        .as_str()
                        .unwrap()
                        .into(),
                    scope: PermissionScope::Once,
                    origin: PermissionOrigin::User,
                }),
            );
            decision.identity.operation_id = self.approval.identity.operation_id.clone();
            commit(
                store,
                &self.invoice,
                1022,
                &[
                    decision,
                    self.invoice.lifecycle(1021, self.at + 2, "running", None),
                ],
            );
        }

        #[cfg(unix)]
        fn retry(&self, store: &mut Store) -> Observation {
            let retry = request(
                &self.invoice,
                1040,
                1041,
                self.at + 6,
                NativeRequestKind::Approval,
            );
            commit(
                store,
                &self.invoice,
                1043,
                &[
                    self.invoice.lifecycle(1042, self.at + 5, "paused", None),
                    retry.clone(),
                ],
            );
            retry
        }

        #[cfg(unix)]
        fn deny_retry(&self, store: &mut Store, retry: &Observation) {
            let ObservationKind::NativeRequest(request) = &retry.kind else {
                unreachable!()
            };
            let mut decision = self.invoice.event(
                1050,
                self.at + 7,
                ObservationKind::PermissionDecision(PermissionDecision {
                    request_id: Some(request.request_id.clone()),
                    decision: PermissionDecisionKind::Denied,
                    capability: "shell".into(),
                    target: COMMAND.into(),
                    scope: PermissionScope::Once,
                    origin: PermissionOrigin::User,
                }),
            );
            decision
                .identity
                .operation_id
                .clone_from(&retry.identity.operation_id);
            commit(store, &self.invoice, 1051, &[decision]);
        }

        fn exit_zero_and_end(&mut self, store: &mut Store) {
            let mut result = self.invoice.event(
                1030,
                self.at + 3,
                ObservationKind::Tool {
                    category: "shell".into(),
                    result: "succeeded".into(),
                    operation: None,
                },
            );
            result.identity.operation_id = self.approval.identity.operation_id.clone();
            commit(
                store,
                &self.invoice,
                1032,
                &[
                    result.clone(),
                    self.invoice.lifecycle(1031, self.at + 4, "completed", None),
                ],
            );
            self.native_details.push((result, json!({"exit_code": 0})));
        }
    }

    fn opaque(key: u64) -> String {
        format!("90ca063f-386e-4756-99df-{key:012x}")
    }

    fn request(
        owner: &Owner,
        key: u64,
        operation: u64,
        at: u64,
        kind: NativeRequestKind,
    ) -> Observation {
        let mut event = owner.event(
            key,
            at,
            ObservationKind::NativeRequest(NativeRequest {
                request_id: format!("{key:064x}"),
                request_kind: kind,
                state: NativeRequestState::Requested,
            }),
        );
        event.identity.operation_id = Some(opaque(operation));
        event
    }

    fn commit(store: &mut Store, owner: &Owner, cursor: u64, events: &[Observation]) {
        let source = owner.source.as_str();
        let previous = store.source_cursor(source).unwrap();
        ObservationStore::commit(store, source, previous.as_deref(), &opaque(cursor), events)
            .unwrap();
    }

    fn setup(scenario: Scenario) -> (Scratch, PathBuf, Store, Demo) {
        let scratch = Scratch::new();
        // Seed the same history that a no-argument, live cockpit will open.
        let database = scratch.0.join(".local/state/agenturm-rust/history.sqlite");
        std::fs::create_dir_all(database.parent().unwrap()).unwrap();
        let mut store = Store::open(&database).unwrap();
        let at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64;
        let demo = Demo::seed(&mut store, &database, at, scenario);
        (scratch, database, store, demo)
    }

    #[test]
    fn attention_demo_replays_scoped_request_decision_and_outcome() {
        let (_scratch, database, mut store, mut demo) = setup(Scenario::Full);
        let state = snapshot(&database, &["status"]);
        let pending = state["pending"].as_array().unwrap();
        assert_eq!(pending.len(), 2);
        for owner in [&demo.invoice, &demo.changelog] {
            assert!(pending.iter().any(|row| {
                row["source_id"] == owner.source.as_str()
                    && row["session_id"].as_str() == owner.identity.session_id.as_deref()
                    && row["turn_id"].as_str() == owner.identity.turn_id.as_deref()
                    && row["worker_id"].as_str() == owner.identity.worker_id.as_deref()
            }));
        }
        assert_eq!(demo.approval.observed_at_unix_ns, demo.at - 4 * MINUTE);
        assert_eq!(demo.detail(&demo.approval).unwrap()["command"], COMMAND);
        let worker_turn = demo.changelog.turn(&store);
        assert!(worker_turn.iter().any(|event| {
            event.observed_at_unix_ns == demo.at - MINUTE
                && matches!(&event.kind, ObservationKind::NativeRequest(request)
                    if request.request_kind == NativeRequestKind::UserInput)
        }));
        let kiro_pending = pending.iter().find(|row| row["source_id"] == KIRO).unwrap();

        let routes = demo.routes.turn(&store);
        let [check, edit, end] = routes.as_slice() else {
            panic!("expected check, edit and turn end")
        };
        assert!(matches!(&check.kind, ObservationKind::Check { result, .. } if result == "passed"));
        assert!(matches!(edit.kind, ObservationKind::FileChange(_)));
        assert_eq!(demo.detail(edit).unwrap()["path"], ROUTES);
        assert_ne!(check.identity.operation_id, edit.identity.operation_id);
        assert!(
            matches!(&end.kind, ObservationKind::Lifecycle { state, .. } if state == "completed")
        );

        let install = demo.install.turn(&store);
        assert!(
            matches!(&install[0].kind, ObservationKind::Lifecycle { state, .. } if state == "running")
        );
        assert_eq!(
            demo.detail(install.last().unwrap()).unwrap()["file_path"],
            README
        );
        let catalog = store.query_sessions(&SessionQuery::latest(20)).unwrap();
        let child = catalog
            .sessions
            .iter()
            .find(|row| Some(&row.session_id) == demo.changelog.identity.session_id.as_ref())
            .unwrap();
        assert_eq!(child.harness_id, demo.changelog.source);
        assert_eq!(child.parent_session_id, demo.release.identity.session_id);
        assert_eq!(child.relationship_kind, Some(RelationshipKind::Delegated));

        demo.allow_once_and_resume(&mut store);
        let answered = demo.invoice.turn(&store);
        let decision = &answered[2];
        let ObservationKind::NativeRequest(request) = &demo.approval.kind else {
            unreachable!()
        };
        assert!(
            matches!(&decision.kind, ObservationKind::PermissionDecision(decision)
            if decision.request_id.as_deref() == Some(request.request_id.as_str())
                && decision.origin == PermissionOrigin::User && decision.scope == PermissionScope::Once
                && decision.decision == PermissionDecisionKind::Allowed && decision.target == COMMAND)
        );
        assert_eq!(decision.identity, demo.approval.identity);
        assert!(
            matches!(&answered[3].kind, ObservationKind::Lifecycle { state, .. } if state == "running")
        );
        assert!(
            !answered
                .iter()
                .any(|event| matches!(event.kind, ObservationKind::Tool { .. }))
        );
        assert_eq!(
            snapshot(&database, &["status"])["pending"],
            json!([kiro_pending])
        );

        demo.exit_zero_and_end(&mut store);
        drop(store);
        let reopened = Store::open_read_only(&database).unwrap();
        let finished = demo.invoice.turn(&reopened);
        assert_eq!(&finished[..answered.len()], answered.as_slice());
        let [outcome, end] = &finished[answered.len()..] else {
            panic!("expected tool result and turn end")
        };
        assert!(
            matches!(&outcome.kind, ObservationKind::Tool { category, result, .. } if category == "shell" && result == "succeeded")
        );
        assert_eq!(outcome.identity, decision.identity);
        assert_eq!(demo.detail(outcome).unwrap()["exit_code"], 0);
        assert!(
            matches!(&end.kind, ObservationKind::Lifecycle { state, .. } if state == "completed")
        );
        assert_eq!(
            snapshot(&database, &["watch", "--once"])["pending"],
            json!([kiro_pending])
        );
    }

    #[cfg(unix)]
    const HANDOFF: &[&str] = &[
        "locate terminal",
        "copy resume",
        "Open Invoice rounding in",
        "Open Changelog in",
        "Verified terminal located",
        "No terminal could be verified",
        "Resume command copied",
    ];

    #[cfg(unix)]
    fn open_cockpit_home(scratch: &Scratch) -> crate::cockpit_pty::Cockpit {
        let mut cockpit = crate::cockpit_pty::Cockpit::launch_classic(
            env!("CARGO_BIN_EXE_agenturm"),
            &scratch.0,
            None,
            60,
            18,
        );
        cockpit.wait(&["Enable local OpenTelemetry tracing"], &[]);
        cockpit.key("S");
        cockpit.wait(&["Agents"], &["Local tracing"]);
        cockpit.wait(
            &["Agenturm command center", "1 Agents", "Invoice rounding"],
            &["Needs you"],
        );
        cockpit.key(":");
        cockpit.key("Home");
        cockpit.wait(&["Open requests, recent results"], &[]);
        cockpit.key("\r");
        cockpit
    }

    #[cfg(unix)]
    fn exact_attention(database: &Path, expected: &[(&Observation, &str)]) {
        let status = snapshot(database, &["status"]);
        assert_eq!(snapshot(database, &["watch", "--once"]), status);
        assert_eq!(status["partial"], false, "{status}");
        let pending = status["pending"].as_array().unwrap();
        assert_eq!(pending.len(), expected.len(), "{status}");
        for (event, reason) in expected {
            let row = json!({
                "source_id": event.harness_id.as_str(),
                "session_id": event.identity.session_id,
                "worker_id": event.identity.worker_id,
                "turn_id": event.identity.turn_id,
                "event_id": event.event_id,
                "revision": event.revision,
                "observed_at_unix_ns": event.observed_at_unix_ns.to_string(),
                "reason_code": reason,
                "seen": false,
            });
            assert!(pending.contains(&row), "missing {row} in {status}");
        }
    }

    #[cfg(unix)]
    fn worker_request(demo: &Demo, store: &Store) -> Observation {
        demo.changelog
            .turn(store)
            .into_iter()
            .find(|event| {
                matches!(&event.kind, ObservationKind::NativeRequest(request)
                if request.request_kind == NativeRequestKind::UserInput)
            })
            .unwrap()
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "real cockpit PTY; set AGENTURM_TEST_PYTHON to a Python 3 interpreter with pyte"]
    fn attention_demo_release_story_through_cockpit() {
        let (scratch, database, mut store, mut demo) = setup(Scenario::Full);
        let input = worker_request(&demo, &store);
        let worker = (&input, "native_user_input_request");
        exact_attention(
            &database,
            &[(&demo.approval, "native_approval_request"), worker],
        );

        let mut cockpit = open_cockpit_home(&scratch);
        let home = cockpit.wait(
            &[
                "Needs you",
                "Invoice rounding",
                "Input requested",
                "Changelog",
                "For review",
                "Reported change after the test passed",
                "Route cleanup",
                "Working",
                "Install guide",
            ],
            &[CODEX, "Selected request"],
        );
        let mut rows = home.lines();
        assert!(rows.next().unwrap().ends_with("Live"), "{home}");
        assert_eq!(rows.next().unwrap(), "Working", "{home}");
        assert!(
            rows.next().unwrap().starts_with("› File operation started"),
            "{home}"
        );
        assert!(rows.next().unwrap().contains("Install guide"), "{home}");

        cockpit.key("j");
        cockpit.wait(&["› Approval requested"], &[]);
        cockpit.key("\r");
        cockpit.wait(
            &[
                "Agenturm / Request",
                "Invoice rounding",
                "Awaiting response",
                "g permission history",
            ],
            HANDOFF,
        );
        // The bundled source is not configured and the HOME contains no native
        // content or terminal bindings. Only the fixture writer answers it.
        cockpit.key("l");
        cockpit.wait(&["Awaiting response"], HANDOFF);
        demo.allow_once_and_resume(&mut store);
        cockpit.wait(
            &["Invoice rounding", "Working · request closed"],
            &["Awaiting response"],
        );
        exact_attention(&database, &[worker]);
        cockpit.key("g");
        cockpit.wait(
            &[
                "Permission history",
                "Invoice rounding",
                "Request observed",
                "Allowed",
                "Recorded history",
            ],
            &["Execution succeeded"],
        );
        cockpit.key("j");
        let selected = cockpit.wait(&["› Decision"], &["Execution succeeded"]);
        assert!(
            selected
                .lines()
                .any(|line| line.starts_with("› Decision") && line.contains("Allowed · shell")),
            "{selected}"
        );

        // Keep the selection live while the writer commits an actual outcome.
        demo.exit_zero_and_end(&mut store);
        let updated = cockpit.wait(&["› Decision", "Execution succeeded"], &[]);
        assert!(
            updated
                .lines()
                .any(|line| line.starts_with("› Decision") && line.contains("Allowed · shell")),
            "{updated}"
        );
        exact_attention(&database, &[worker]);
        cockpit.resize(120, 32);
        let wide_footer = format!("{} ↑↓ select · Enter event", "\n".repeat(20));
        let wide = cockpit.wait(&["› Decision", "Execution succeeded", &wide_footer], &[]);
        assert!(
            wide.lines()
                .nth(31)
                .unwrap_or_default()
                .contains("Enter event"),
            "{wide}"
        );
        cockpit.key("\r");
        let decision_fields = [
            "Permission event · pinned",
            "Invoice rounding",
            "Allowed",
            "Scope · once",
            "Origin · User",
            COMMAND,
            "Request reference",
        ];
        let decision = cockpit.wait(&decision_fields, &["Execution succeeded"]);
        cockpit.key("\x1b");
        cockpit.wait(
            &["Permission history", "› Decision"],
            &["Permission event · pinned"],
        );
        cockpit.key("j");
        cockpit.wait(&["› Outcome", "Execution succeeded"], &["› Decision"]);
        cockpit.key("\r");
        let outcome_fields = [
            "Permission event · pinned",
            "Invoice rounding",
            "Execution succeeded",
            "Request reference",
            "Decision reference",
        ];
        let outcome = cockpit.wait(&outcome_fields, &["Tool call denied"]);
        cockpit.key("\x1b");
        cockpit.wait(
            &["Permission history", "› Outcome"],
            &["Permission event · pinned"],
        );
        cockpit.key("\x1b");
        cockpit.wait(
            &[
                "Agenturm / Request",
                "Invoice rounding",
                "For review · request closed",
            ],
            &[],
        );
        cockpit.key("\x1b");
        let home = cockpit.wait(
            &[
                "For review",
                "Selected review",
                "Invoice rounding",
                "No check recorded",
            ],
            &["Agenturm / Request"],
        );
        let mut lines = home.lines();
        assert!(
            lines.any(|line| line.starts_with('›') && line.contains("No check recorded")),
            "{home}"
        );
        assert!(
            lines
                .next()
                .unwrap_or_default()
                .split('│')
                .next()
                .unwrap()
                .contains("Invoice rounding"),
            "{home}"
        );
        cockpit.key("\r");
        cockpit.wait(
            &["Review · exact turn", "Invoice rounding", "Enter evidence"],
            &["Needs you"],
        );
        cockpit.key("g");
        cockpit.wait(
            &[
                "Permission history",
                "Invoice rounding",
                "Execution succeeded",
            ],
            &[],
        );
        cockpit.key("j");
        cockpit.wait(&["› Decision"], &[]);
        cockpit.key("\r");
        assert_eq!(
            cockpit.wait(&decision_fields, &["Execution succeeded"]),
            decision
        );
        cockpit.key("\x1b");
        cockpit.wait(
            &["Permission history", "› Decision"],
            &["Permission event · pinned"],
        );
        cockpit.key("j");
        cockpit.wait(&["› Outcome", "Execution succeeded"], &[]);
        cockpit.key("\r");
        assert_eq!(
            cockpit.wait(&outcome_fields, &["Tool call denied"]),
            outcome
        );
        cockpit.key("\x1b");
        cockpit.wait(
            &["Permission history", "› Outcome"],
            &["Permission event · pinned"],
        );
        cockpit.key("\x1b");
        cockpit.wait(
            &["Invoice rounding", "Enter evidence"],
            &["Permission history"],
        );
        cockpit.key("\x1b");
        cockpit.wait(&["Selected review", "Needs you", "Input requested"], &[]);

        // The verified-empty state must not be inferred merely from closing one request.
        commit(
            &mut store,
            &demo.changelog,
            2020,
            &[demo
                .changelog
                .lifecycle(2021, demo.at + 5, "completed", None)],
        );
        cockpit.wait(
            &["No open requests", "For review", "Install guide"],
            &["Needs you", "Input requested", "Request history incomplete"],
        );
        exact_attention(&database, &[]);
        cockpit.key("q");
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "real cockpit PTY; set AGENTURM_TEST_PYTHON to a Python 3 interpreter with pyte"]
    fn attention_demo_degraded_story_through_cockpit() {
        let (scratch, database, store, demo) = setup(Scenario::MetadataOnly);
        // An unreadable live configuration must not hide saved requests or
        // create a handoff merely because a recorded source is recognizable.
        std::fs::write(database.with_file_name("live-sources.json"), b"not JSON").unwrap();
        let input = worker_request(&demo, &store);
        let worker = (&input, "native_user_input_request");
        let mut cockpit = open_cockpit_home(&scratch);
        cockpit.wait(
            &[
                "Needs you",
                "Invoice rounding",
                "Changelog",
                "Showing saved history · collection unavailable",
            ],
            &[COMMAND, "No open requests"],
        );
        exact_attention(
            &database,
            &[(&demo.approval, "native_approval_request"), worker],
        );
        cockpit.key("j");
        cockpit.wait(&["› Approval requested"], &[]);
        cockpit.key("\r");
        cockpit.wait(
            &[
                "Agenturm / Request",
                "Invoice rounding",
                "Awaiting response",
            ],
            &[COMMAND],
        );
        cockpit.key("g");
        cockpit.wait(
            &[
                "Permission history",
                "Request observed",
                "No decision recorded in this view",
            ],
            &["Decision", "Outcome", COMMAND],
        );
        cockpit.key("\r");
        cockpit.wait(
            &[
                "Permission event · pinned",
                "Request observed",
                "Request · Approval",
                "Source reference",
            ],
            &["Decision reference", COMMAND],
        );
        cockpit.key("\x1b");
        cockpit.wait(
            &["Permission history", "› Request"],
            &["Permission event · pinned"],
        );
        cockpit.key("\x1b");
        cockpit.wait(&["Agenturm / Request", "Awaiting response"], &[]);
        cockpit.key("\x1b");
        cockpit.wait(&["Needs you", "› Approval requested"], &[]);
        cockpit.key("j");
        cockpit.wait(&["› Input requested"], &[]);
        cockpit.key("\r");
        cockpit.wait(
            &[
                "Agenturm / Request",
                "Release notes › Changelog",
                "Input requested",
                "Awaiting response",
            ],
            HANDOFF,
        );
        cockpit.key("l");
        cockpit.wait(&["Release notes › Changelog", "Awaiting response"], HANDOFF);
        cockpit.key("g");
        cockpit.wait(
            &[
                "Permission history",
                "Release notes › Changelog",
                "Request observed",
            ],
            &["Decision", "Outcome"],
        );
        cockpit.key("\r");
        cockpit.wait(&["Permission event · pinned", "Request · User input"], &[]);
        cockpit.key("q");
        drop(cockpit);

        // A later retry in the *same* turn must not borrow the first attempt's
        // successful outcome or decision, even though the command is identical.
        let (scratch, database, mut store, mut demo) = setup(Scenario::Full);
        let input = worker_request(&demo, &store);
        let worker = (&input, "native_user_input_request");
        demo.allow_once_and_resume(&mut store);
        demo.exit_zero_and_end(&mut store);
        let retry = demo.retry(&mut store);
        exact_attention(&database, &[(&retry, "native_approval_request"), worker]);
        let mut cockpit = open_cockpit_home(&scratch);
        cockpit.wait(&["Needs you", "Invoice rounding", "Changelog"], &[]);
        // After Working, the older Kiro request precedes the invoice retry.
        cockpit.key("j");
        cockpit.wait(&["› Input requested"], &[]);
        cockpit.key("j");
        let home = cockpit.wait(&["› Approval requested"], &[]);
        assert!(
            home.lines()
                .skip_while(|line| !line.starts_with("› Approval requested"))
                .nth(1)
                .unwrap()
                .contains("Invoice rounding"),
            "{home}"
        );
        cockpit.key("\r");
        cockpit.wait(
            &[
                "Agenturm / Request",
                "Invoice rounding",
                "Awaiting response",
            ],
            HANDOFF,
        );
        cockpit.key("g");
        cockpit.wait(
            &["Permission history", "Request observed"],
            &["Decision", "Execution succeeded"],
        );
        demo.deny_retry(&mut store, &retry);
        cockpit.wait(
            &["Permission history", "Denied", "Recorded history"],
            &["Execution succeeded"],
        );
        exact_attention(&database, &[worker]);
        cockpit.key("j");
        cockpit.wait(&["› Decision"], &[]);
        cockpit.key("\r");
        cockpit.wait(
            &[
                "Permission event · pinned",
                "Denied",
                "Scope · once",
                "Origin · User",
                "Request reference",
            ],
            &["Execution succeeded", "Decision reference"],
        );
        cockpit.key("q");
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "real cockpit PTY; set AGENTURM_TEST_PYTHON to a Python 3 interpreter with pyte"]
    fn lifecycle_failure_and_abort_story_through_cockpit() {
        let (scratch, database, mut store, demo) = setup(Scenario::MetadataOnly);
        let failed = Owner::new(CODEX, 510, false);
        let aborted = Owner::new(CODEX, 520, false);
        commit(
            &mut store,
            &failed,
            530,
            &[failed.lifecycle(531, demo.at + MINUTE, "failed", Some("process_exit"))],
        );
        commit(
            &mut store,
            &aborted,
            540,
            &[aborted.lifecycle(541, demo.at + 2 * MINUTE, "interrupted", None)],
        );
        failed.label(&database, "lifecycle-failed", "Lifecycle failure", demo.at);
        aborted.label(&database, "lifecycle-aborted", "Lifecycle abort", demo.at);

        let mut cockpit = open_cockpit_home(&scratch);
        cockpit.key("E");
        cockpit.wait(
            &[
                "E Failed/interrupted runs",
                "Lifecycle failure",
                "Lifecycle abort",
            ],
            &[],
        );
        cockpit.key("q");
    }

    #[test]
    fn attention_demo_keeps_metadata_only_and_hidden_variants_distinct() {
        let (_scratch, _, store, demo) = setup(Scenario::MetadataOnly);
        assert!(demo.invoice.turn(&store).contains(&demo.approval));
        assert!(demo.detail(&demo.approval).is_none());

        let (_scratch, _, store, demo) = setup(Scenario::ConcurrentRequests);
        let events = demo.invoice.turn(&store);
        let requests = events
            .iter()
            .filter_map(|event| match &event.kind {
                ObservationKind::NativeRequest(request) => Some((event, request)),
                _ => None,
            })
            .collect::<Vec<_>>();
        let [(first, a), (second, b)] = requests.as_slice() else {
            panic!("expected two requests in one turn")
        };
        assert_eq!(first.harness_id, second.harness_id);
        assert_eq!(first.identity.session_id, second.identity.session_id);
        assert_eq!(first.identity.turn_id, second.identity.turn_id);
        assert_eq!(first.identity.worker_id, second.identity.worker_id);
        assert_ne!(first.identity.operation_id, second.identity.operation_id);
        assert_ne!(first.event_id, second.event_id);
        assert_ne!(a.request_id, b.request_id);
        assert!(demo.detail(second).is_none());

        let (_scratch, database, store, _) = setup(Scenario::DuplicateWorkers);
        let ledger = WorkspaceLedger::open(&database).unwrap();
        let names = ledger.session_task_titles(Some(&store)).unwrap();
        let workers = [
            Owner::new(KIRO, 210, true),
            Owner::new(OTHER_KIRO, 230, true),
        ];
        let requests = workers.each_ref().map(|worker| {
            assert!(names.iter().any(|(source, session, title)| {
                source == &worker.source
                    && Some(session) == worker.identity.session_id.as_ref()
                    && title == "Changelog"
            }));
            let event = worker
                .turn(&store)
                .into_iter()
                .find(|event| matches!(event.kind, ObservationKind::NativeRequest(_)))
                .unwrap();
            assert_eq!(event.harness_id, worker.source);
            assert_eq!(event.identity.session_id, worker.identity.session_id);
            assert_eq!(event.identity.worker_id, worker.identity.worker_id);
            assert_eq!(event.identity.turn_id, worker.identity.turn_id);
            event
        });
        let [first, second] = requests;
        assert_ne!(first.harness_id, second.harness_id);
        assert_ne!(first.identity.session_id, second.identity.session_id);
        assert_ne!(first.identity.worker_id, second.identity.worker_id);
        assert_ne!(first.identity.turn_id, second.identity.turn_id);
        assert_ne!(first.event_id, second.event_id);
    }
}

#[cfg(unix)]
#[test]
#[ignore = "Opt-in real PTY benchmark; requires Python 3"]
fn live_fixture_receipt_to_visible_roster_latency() {
    use std::io::Write;

    fn now_ns() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64
    }

    const SAMPLES: usize = 24;
    let scratch = Scratch::new();
    let database = scratch.0.join("live-timing.sqlite");
    let source = ExtensionId::parse("harness.codex").unwrap();
    let mut writer = Store::open(&database).unwrap();
    let initial = lifecycle(&source, "initial", "running", None, now_ns());
    ObservationStore::commit(&mut writer, source.as_str(), None, "initial", &[initial]).unwrap();

    let mut pty = Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../scripts/pty_render_capture.py"
        ))
        .arg(env!("CARGO_BIN_EXE_agenturm"))
        .arg(&database)
        .arg("Working")
        .env("HOME", &scratch.0)
        .env("XDG_CONFIG_HOME", &scratch.0)
        .env("XDG_STATE_HOME", &scratch.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut commands = pty.stdin.take().unwrap();
    let mut replies = BufReader::new(pty.stdout.take().unwrap());
    let mut line = String::new();
    replies.read_line(&mut line).unwrap();
    assert_eq!(line.trim(), "ready");

    let mut latency_ms = Vec::new();
    let mut ingest_us = Vec::new();
    let mut previous = String::from("initial");
    for sample in 0..SAMPLES {
        if sample > 0 {
            // Close the prior request before emitting a distinct one. The
            // intermediate Working state also makes each target marker a
            // contiguous set of changed terminal cells in Ratatui output.
            let event = format!("resolved-fixture-{sample:02}");
            let resolved = lifecycle(&source, &event, "running", None, now_ns());
            ObservationStore::commit(
                &mut writer,
                source.as_str(),
                Some(&previous),
                &event,
                &[resolved],
            )
            .unwrap();
            writeln!(commands, "{} Working", now_ns()).unwrap();
            line.clear();
            assert_ne!(
                replies.read_line(&mut line).unwrap(),
                0,
                "missing resolution frame"
            );
            previous = event;
        }
        let (reason, marker) = if sample % 2 == 0 {
            ("codex_approval_request", "Approval")
        } else {
            ("codex_user_input_request", "Input")
        };
        let event = format!("live-fixture-{sample:02}");
        let emitted_ns = now_ns();
        let pending = lifecycle(&source, &event, "paused", Some(reason), emitted_ns);
        ObservationStore::commit(
            &mut writer,
            source.as_str(),
            Some(&previous),
            &event,
            &[pending],
        )
        .unwrap();
        let receipt_ns = now_ns();
        ingest_us.push(receipt_ns.saturating_sub(emitted_ns) / 1_000);
        writeln!(commands, "{receipt_ns} {marker}").unwrap();
        line.clear();
        replies.read_line(&mut line).unwrap();
        latency_ms.push(
            line.trim()
                .parse::<u64>()
                .unwrap_or_else(|_| panic!("missing PTY sample {sample} for {marker}: {line:?}")),
        );
        previous = event;
    }
    drop(commands);
    assert!(pty.wait().unwrap().success());
    latency_ms.sort_unstable();
    ingest_us.sort_unstable();
    let p95 = (SAMPLES * 95).div_ceil(100) - 1;
    eprintln!(
        "Open PTY, synthetic local history, n={SAMPLES}: emit-to-receipt p95={} µs; receipt-to-visible p50={} ms, p95={} ms, max={} ms",
        ingest_us[p95],
        latency_ms[SAMPLES / 2],
        latency_ms[p95],
        latency_ms[SAMPLES - 1]
    );
}

#[test]
fn attention_rejects_missing_history_without_creating_state() {
    let scratch = Scratch::new();
    let missing = scratch.0.join("absent.sqlite");
    let output = attention(&missing, &["status"]).output().unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(!missing.exists());
    assert_eq!(std::fs::read_dir(&scratch.0).unwrap().count(), 0);
}

#[cfg(target_os = "linux")]
#[test]
fn desktop_attention_claims_only_fresh_exact_requests_once_across_processes() {
    use agenturm_kernel::native_review::{NativeRequest, NativeRequestKind, NativeRequestState};
    use std::os::unix::fs::PermissionsExt;

    let scratch = Scratch::new();
    let database = scratch.0.join("history.sqlite");
    let out = scratch.0.join("notified");
    let notifier = scratch.0.join("notify-send");
    std::fs::write(&notifier, b"#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$AGENTURM_TEST_NOTIFICATION_LOG\"\nexit \"$AGENTURM_TEST_NOTIFY_STATUS\"\n").unwrap();
    std::fs::set_permissions(&notifier, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut writer = Store::open(&database).unwrap();
    let source = ExtensionId::parse("harness.codex").unwrap();
    // A raw page can be partial while its recent native-clock window is complete.
    let inactive = ExtensionId::parse("harness.inactive").unwrap();
    let mut inactive_cursor = None;
    for batch in 0..5 {
        let rows = (0..1000)
            .map(|row| Observation {
                harness_id: inactive.clone(),
                event_id: format!("old-{batch}-{row}"),
                revision: 0,
                identity: ObservationIdentity::session("inactive"),
                observed_at_unix_ns: 1,
                kind: ObservationKind::SessionStarted,
            })
            .collect::<Vec<_>>();
        let next = batch.to_string();
        ObservationStore::commit(
            &mut writer,
            inactive.as_str(),
            inactive_cursor.as_deref(),
            &next,
            &rows,
        )
        .unwrap();
        inactive_cursor = Some(next);
    }
    let mut cursor: Option<String> = None;
    let mut commit = |offset: u64, turn: &str, time: u64, corroborated: bool, state: &str| {
        let base = format!("codex:fixture:{offset}");
        let mut paused = lifecycle(
            &source,
            &format!("{base}:lifecycle"),
            state,
            (state == "paused").then_some("codex_approval_request"),
            time,
        );
        paused.identity.turn_id = Some(turn.into());
        let mut records = vec![paused.clone()];
        if corroborated {
            records.push(Observation {
                event_id: format!("{base}:native-request"),
                kind: ObservationKind::NativeRequest(NativeRequest {
                    request_id: format!("{offset:064x}"),
                    request_kind: NativeRequestKind::Approval,
                    state: NativeRequestState::Requested,
                }),
                ..paused
            });
        }
        let next = offset.to_string();
        ObservationStore::commit(
            &mut writer,
            source.as_str(),
            cursor.as_deref(),
            &next,
            &records,
        )
        .unwrap();
        cursor = Some(next);
    };
    let now = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64
    };
    let poll = |status: &str| {
        let output = attention(&database, &["watch", "--once", "--desktop"])
            .env("PATH", &scratch.0)
            .env("AGENTURM_TEST_NOTIFICATION_LOG", &out)
            .env("AGENTURM_TEST_NOTIFY_STATUS", status)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let state = scratch.0.join("history.sqlite.desktop-attention.sqlite");
    commit(1, "initial-turn", now(), true, "paused");
    assert_eq!(snapshot(&database, &["watch", "--once"])["partial"], false);
    assert!(!state.exists());
    let desktop = poll("0");
    assert_eq!(desktop["partial"], false);
    assert!(desktop["desktop_delivery"].is_null());
    assert!(state.exists());
    assert_eq!(
        std::fs::metadata(&state).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(!out.exists());

    commit(2, "backfilled-turn", 1, true, "paused");
    assert!(poll("0")["desktop_delivery"].is_null());
    assert!(!out.exists());
    commit(3, "unverified-turn", now(), false, "paused");
    assert_eq!(poll("0")["desktop_delivery"], "deferred_source_clock");
    assert!(!out.exists());
    commit(4, "unverified-turn", now(), false, "completed");
    commit(5, "actual-turn", now(), true, "paused");
    assert_eq!(poll("0")["desktop_delivery"], "delivered");
    assert!(poll("0")["desktop_delivery"].is_null());
    commit(6, "seen-turn", now(), true, "paused");
    let ledger = WorkspaceLedger::open(&database).unwrap();
    let anchor = WorkspaceAnchor {
        harness_id: source.clone(),
        session_id: "session".into(),
        worker_id: None,
        turn_id: Some("seen-turn".into()),
    };
    assert!(
        ledger
            .mark_request_seen(&anchor, "codex:fixture:6:lifecycle", 0)
            .unwrap()
    );
    assert!(poll("0")["desktop_delivery"].is_null());
    commit(7, "failed-delivery-turn", now(), true, "paused");
    assert_eq!(poll("1")["desktop_delivery"], "failed");
    assert!(poll("0")["desktop_delivery"].is_null());
    let output = std::fs::read_to_string(out).unwrap();
    assert_eq!(output.lines().count(), 2);
    for line in output.lines() {
        assert_eq!(
            line,
            "--app-name=Agenturm -- Agenturm attention Approval requested. Open Agenturm to inspect and respond in the agent terminal."
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn workflow_policy_delivers_only_proven_native_threshold_crossings() {
    use agenturm_kernel::native_attention::{
        NativeAttentionCapture, NativeAttentionKind, NativeAttentionScope,
    };
    use agenturm_kernel::workflow_notifications::{
        WorkflowNotificationAuthority, WorkflowPolicyChange, WorkflowThresholds,
    };
    use agenturm_kernel::{NativeCostBasis, ObservationQuery, ReportedCost};
    use std::os::unix::fs::PermissionsExt;

    let scratch = Scratch::new();
    let database = scratch.0.join("history.sqlite");
    let log = scratch.0.join("notification-argv");
    let notifier = scratch.0.join("notify-send");
    std::fs::write(&notifier, b"#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$AGENTURM_TEST_NOTIFICATION_LOG\"\nexit \"$AGENTURM_TEST_NOTIFY_STATUS\"\n").unwrap();
    std::fs::set_permissions(&notifier, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut writer = Store::open(&database).unwrap();
    let ledger = WorkspaceLedger::open(&database).unwrap();
    let source = ExtensionId::parse("harness.codex").unwrap();
    let bridge = ExtensionId::parse("otlp.fixture-clock").unwrap();
    let now = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64
    };
    let point = |store: &Store| WorkflowNotificationAuthority {
        history_identity: store.history_identity().unwrap(),
        snapshot_id: store
            .query_observations(&ObservationQuery::latest(1))
            .unwrap()
            .snapshot_id,
    };
    let notify_poll = |exit: &str| {
        let result = attention(&database, &["watch", "--once", "--desktop"])
            .env("PATH", &scratch.0)
            .env("AGENTURM_TEST_NOTIFICATION_LOG", &log)
            .env("AGENTURM_TEST_NOTIFY_STATUS", exit)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        serde_json::from_slice::<Value>(&result.stdout).unwrap()
    };
    let budget_rows = |event: &str, amount, at| {
        let base = lifecycle(&source, event, "running", None, at);
        let cost_id = format!("{event}:cost");
        let mut cost_identity = base.identity.clone();
        cost_identity.operation_id = Some(event.into());
        [
            Observation {
                kind: ObservationKind::Message {
                    role: "assistant".into(),
                },
                ..base.clone()
            },
            Observation {
                identity: cost_identity,
                event_id: cost_id,
                kind: ObservationKind::ReportedCost(
                    ReportedCost::native_amount(
                        "USD",
                        NativeCostBasis::ProviderReported,
                        &serde_json::value::RawValue::from_string(format!("0.{amount:09}"))
                            .unwrap(),
                    )
                    .unwrap(),
                ),
                ..base.clone()
            },
            Observation {
                event_id: format!("{event}:usage"),
                kind: ObservationKind::Usage {
                    input_tokens: Some(amount),
                    output_tokens: Some(0),
                    cache_read_tokens: None,
                    cache_write_tokens: None,
                    total_tokens: None,
                },
                ..base
            },
        ]
    };
    let start_bridge = |store: &mut Store, turn: &str, sender: u64| {
        let capture = NativeAttentionCapture {
            history_binding: store.history_identity().unwrap(),
            scope: NativeAttentionScope {
                source_id: source.as_str().into(),
                session_id: "session".into(),
                turn_id: turn.into(),
                worker_id: None,
            },
            sender_id: format!("{sender:032x}"),
            event_id: "start".into(),
            sequence: 1,
            kind: NativeAttentionKind::TurnStarted,
            request_id: None,
            source_time_unix_ns: None,
        };
        store
            .admit_native_attention(&bridge, &capture, None)
            .unwrap();
    };
    let started = lifecycle(&source, "running", "running", None, now());
    let mut initial = vec![started];
    initial.extend(budget_rows("message-zero", 0, now()));
    ObservationStore::commit(&mut writer, source.as_str(), None, "first", &initial).unwrap();
    ledger
        .change_workflow_notification_policy(
            &point(&writer),
            0,
            now(),
            WorkflowPolicyChange::SetThresholds(WorkflowThresholds {
                tokens: 10,
                usd_nanos: 100,
                duration_ns: 0,
            }),
            || Ok(()),
        )
        .unwrap();
    ledger
        .change_workflow_notification_policy(
            &point(&writer),
            1,
            now(),
            WorkflowPolicyChange::SetDesktop(true),
            || Ok(()),
        )
        .unwrap();
    assert!(notify_poll("0")["desktop_delivery"].is_null());
    assert!(!log.exists());
    start_bridge(&mut writer, "turn", 1);
    assert!(notify_poll("0")["desktop_delivery"].is_null());
    assert!(!log.exists());
    let above = budget_rows("message-above", 200, now());
    ObservationStore::commit(&mut writer, source.as_str(), Some("first"), "above", &above).unwrap();
    assert_eq!(notify_poll("1")["desktop_delivery"], "failed");
    assert!(notify_poll("0")["desktop_delivery"].is_null());
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        "--app-name=Agenturm -- Agenturm attention 2 workflow alerts. Open Workflow to inspect.\n"
    );

    ledger
        .change_workflow_notification_policy(
            &point(&writer),
            2,
            now(),
            WorkflowPolicyChange::SetThresholds(WorkflowThresholds {
                tokens: 0,
                usd_nanos: 0,
                duration_ns: 2_000_000_000,
            }),
            || Ok(()),
        )
        .unwrap();
    let old = lifecycle(&source, "done", "completed", None, now());
    let mut running = lifecycle(&source, "timed-running", "running", None, now());
    running.identity.turn_id = Some("timed".into());
    ObservationStore::commit(
        &mut writer,
        source.as_str(),
        Some("above"),
        "timed",
        &[old, running],
    )
    .unwrap();
    start_bridge(&mut writer, "timed", 2);
    assert!(notify_poll("0")["desktop_delivery"].is_null());
    std::thread::sleep(Duration::from_millis(2_025));
    assert_eq!(notify_poll("0")["desktop_delivery"], "delivered");
    assert!(notify_poll("0")["desktop_delivery"].is_null());
    assert_eq!(
        std::fs::read_to_string(&log).unwrap().lines().last(),
        Some("--app-name=Agenturm -- Agenturm attention Workflow alert. Open Workflow to inspect.")
    );
    assert_eq!(std::fs::read_to_string(log).unwrap().lines().count(), 2);
}

#[cfg(target_os = "macos")]
#[test]
fn mac_desktop_attention_uses_fixed_osascript_argv_and_keeps_failed_requests_pending() {
    use agenturm_kernel::native_review::{NativeRequest, NativeRequestKind, NativeRequestState};
    use std::os::unix::fs::PermissionsExt;

    const PRIVATE_SENTINEL: &str = "D026_SESSION_PRIVATE_9f2c";
    let scratch = Scratch::new();
    let database = scratch.0.join("history.sqlite");
    let capture = scratch.0.join("notification-argv");
    let notifier = scratch.0.join("osascript");
    let script = format!(
        r#"#!/bin/sh
printf '%s\000' "$@" >> '{}'
if [ "$AGENTURM_TEST_NOTIFY_MODE" = "denied" ]; then
  printf 'execution error: Notifications are not allowed. (-1743)\n' >&2
  exit 1
fi
if [ "$AGENTURM_TEST_NOTIFY_MODE" = "failed" ]; then
  printf 'execution error: synthetic notification failure\n' >&2
  exit 1
fi
exit 0
"#,
        capture.display()
    );
    std::fs::write(&notifier, script).unwrap();
    std::fs::set_permissions(&notifier, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut writer = Store::open(&database).unwrap();
    let source = ExtensionId::parse("harness.codex").unwrap();
    let now = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64
    };
    let mut cursor: Option<String> = None;
    let mut commit = |offset: u64| {
        let base = format!("codex:mac-fixture:{offset}");
        let mut paused = lifecycle(
            &source,
            &format!("{base}:lifecycle"),
            "paused",
            Some("codex_approval_request"),
            now(),
        );
        paused.identity.session_id = Some(PRIVATE_SENTINEL.into());
        paused.identity.turn_id = Some(format!("turn-{offset}"));
        let companion = Observation {
            event_id: format!("{base}:native-request"),
            kind: ObservationKind::NativeRequest(NativeRequest {
                request_id: format!("{offset:064x}"),
                request_kind: NativeRequestKind::Approval,
                state: NativeRequestState::Requested,
            }),
            ..paused.clone()
        };
        let next = offset.to_string();
        ObservationStore::commit(
            &mut writer,
            source.as_str(),
            cursor.as_deref(),
            &next,
            &[paused, companion],
        )
        .unwrap();
        cursor = Some(next);
    };
    let poll = |mode: &str| {
        let output = attention(&database, &["watch", "--once", "--desktop"])
            .env("PATH", &scratch.0)
            .env("AGENTURM_TEST_NOTIFY_MODE", mode)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    assert_eq!(snapshot(&database, &["status"])["partial"], false);
    commit(1);
    assert!(poll("ok")["desktop_delivery"].is_null());
    assert!(!capture.exists());

    std::thread::sleep(Duration::from_millis(2));
    commit(2);
    assert_eq!(poll("failed")["desktop_delivery"], "failed");
    assert!(poll("ok")["desktop_delivery"].is_null());
    std::thread::sleep(Duration::from_millis(2));
    commit(3);
    assert_eq!(poll("ok")["desktop_delivery"], "delivered");
    assert!(poll("ok")["desktop_delivery"].is_null());
    std::thread::sleep(Duration::from_millis(2));
    commit(4);
    assert_eq!(poll("denied")["desktop_delivery"], "unavailable");

    let status = snapshot(&database, &["status"]);
    let denied = status["pending"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["event_id"] == "codex:mac-fixture:4:lifecycle")
        .expect("denied request remains pending");
    assert_eq!(denied["seen"], false);
    let workflow = snapshot(&database, &["status", "--workflow"]);
    let receipt = workflow["workflow"]["request_deliveries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["event_id"] == "codex:mac-fixture:4:lifecycle")
        .expect("unavailable delivery receipt is retained");
    assert_eq!(receipt["state"], "unavailable");
    assert_eq!(receipt["attempts"], "1");

    let raw = std::fs::read(&capture).unwrap();
    assert!(!String::from_utf8_lossy(&raw).contains(PRIVATE_SENTINEL));
    let args = raw
        .split(|byte| *byte == 0)
        .filter(|bytes| !bytes.is_empty())
        .collect::<Vec<_>>();
    assert_eq!(args.len(), 3 * 4);
    for call in args.chunks(4) {
        assert_eq!(String::from_utf8_lossy(call[0]), "-e");
        let script = String::from_utf8_lossy(call[1]);
        assert!(script.contains("display notification"));
        assert!(script.contains("item 2 of argv"));
        assert!(script.contains("item 1 of argv"));
        assert!(!script.contains(PRIVATE_SENTINEL));
        assert!(!script.contains("Approval requested."));
        assert_eq!(String::from_utf8_lossy(call[2]), "Agenturm attention");
        assert_eq!(
            String::from_utf8_lossy(call[3]),
            "Approval requested. Open Agenturm to inspect and respond in the agent terminal."
        );
    }
}

fn lifecycle(
    source: &ExtensionId,
    event: &str,
    state: &str,
    reason: Option<&str>,
    timestamp: u64,
) -> Observation {
    let mut identity = ObservationIdentity::session("session");
    identity.turn_id = Some("turn".into());
    Observation {
        harness_id: source.clone(),
        event_id: event.into(),
        revision: 0,
        identity,
        observed_at_unix_ns: timestamp,
        kind: ObservationKind::Lifecycle {
            state: state.into(),
            reason_code: reason.map(str::to_owned),
        },
    }
}

fn attention(database: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_agenturm"));
    command
        .arg("attention")
        .args(args)
        .arg("--db")
        .arg(database);
    command
}

fn next_json(reader: &mut impl BufRead) -> Value {
    let mut line = String::new();
    assert_ne!(
        reader.read_line(&mut line).unwrap(),
        0,
        "expected attention notification"
    );
    serde_json::from_str(&line).unwrap()
}

fn snapshot(database: &Path, args: &[&str]) -> Value {
    let output = attention(database, args).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        use std::io::ErrorKind;
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "agenturm-attention-test-{}-{nonce}-{sequence}",
                std::process::id(),
            ));
            match std::fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => panic!("create attention test scratch directory: {error}"),
            }
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
