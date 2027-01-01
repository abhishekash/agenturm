use super::fixture::{Action, FixtureRequest, FixtureServer};
use super::protocol::{
    ReadFailure, ReaderHistoryReply, ReaderHistoryRequest, Reply, Request, VERSION,
};
use super::*;
use crate::HistoryReader;
use agenturm_kernel::retained_history::HistoryProjection;
use agenturm_kernel::{
    ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationPage, ReadSnapshot,
};
use agenturm_store::request_index_page::{RequestPage, RequestQuery};
use agenturm_store::{ReviewVersion, SessionPage, SessionPosition, SessionQuery, SessionSummary};
use serde_json::json;
use std::fs;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

struct TokenFile {
    root: PathBuf,
    path: PathBuf,
}

impl TokenFile {
    fn new(token: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "agenturm-remote-client-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let path = root.join("token");
        fs::write(&path, token).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        Self { root, path }
    }
}

impl Drop for TokenFile {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn attach_options(address: SocketAddr, token: &Path) -> Result<RemoteHistoryOptions, String> {
    parse(&[
        "--endpoint".into(),
        format!("http://{address}"),
        "--token-file".into(),
        token.to_string_lossy().into_owned(),
    ])
}

fn reply(history_identity: &str, result: Result<ReaderHistoryReply, ReadFailure>) -> Vec<u8> {
    serde_json::to_vec(&Reply {
        version: VERSION,
        history_identity: history_identity.into(),
        result,
    })
    .unwrap()
}

fn request_of(request: &FixtureRequest) -> Request {
    serde_json::from_value(request.body.clone()).unwrap()
}

#[test]
fn attach_options_enforce_loopback_endpoint_token_file_and_no_local_paths() {
    let tokens = TokenFile::new(&"1".repeat(64));
    let base = |endpoint: &str| {
        [
            "--endpoint".to_owned(),
            endpoint.into(),
            "--token-file".into(),
            tokens.path.to_string_lossy().into_owned(),
        ]
    };
    let options = parse(&base("http://127.0.0.1:4318")).unwrap();
    assert_eq!(options.endpoint(), "127.0.0.1:4318".parse().unwrap());
    let options = parse(&base("http://127.0.0.1:4318/")).unwrap();
    assert_eq!(options.endpoint(), "127.0.0.1:4318".parse().unwrap());
    let options = parse(&base("http://[::1]:4318")).unwrap();
    assert_eq!(options.endpoint(), "[::1]:4318".parse().unwrap());
    for endpoint in [
        "https://127.0.0.1:4318",
        "http://localhost:4318",
        "http://192.0.2.1:4318",
        "http://127.0.0.1:0",
        "http://127.0.0.1",
        "http://127.0.0.1:4318/path",
    ] {
        assert!(parse(&base(endpoint)).is_err(), "{endpoint}");
    }
    assert!(parse(&["--endpoint".into(), "http://127.0.0.1:4318".into()]).is_err());
    let mut with_db = base("http://127.0.0.1:4318").to_vec();
    with_db.extend(["--db".into(), "history.sqlite".into()]);
    assert!(parse(&with_db).is_err());
    let mut with_bad_protocol = base("http://127.0.0.1:4318").to_vec();
    with_bad_protocol.extend(["--receiver-protocol".into(), "python-v0.2.7".into()]);
    assert!(parse(&with_bad_protocol).is_err());

    let invalid = TokenFile::new("not-a-token");
    let error =
        RemoteStore::open(&attach_options("127.0.0.1:1".parse().unwrap(), &invalid.path).unwrap())
            .err()
            .unwrap();
    assert!(error.contains("Bearer token file"), "{error}");
    assert!(!tokens.root.join("history.sqlite").exists());
}

#[test]
fn attach_identity_roster_paging_and_pinned_snapshot_round_trip() {
    let token = "1".repeat(64);
    let tokens = TokenFile::new(&token);
    let identity = "a".repeat(32);
    let binding = format!("{identity}:{}", "b".repeat(32));
    let snapshot: ReadSnapshot = format!("r1:{}:9", "c".repeat(32)).parse().unwrap();
    let cursor = SessionPosition {
        observed_at_unix_ns: 123,
        harness_id: "harness.fixture".into(),
        session_id: "session-1".into(),
        snapshot_id: snapshot,
    };
    let seen = std::sync::Arc::new(AtomicU64::new(0));
    let handler_seen = std::sync::Arc::clone(&seen);
    let expected_binding = binding.clone();
    let expected_identity = identity.clone();
    let expected_cursor = cursor.clone();
    let server = FixtureServer::start(&token, move |request, _| {
        let frame = request_of(request);
        assert_eq!(frame.version, VERSION);
        let index = handler_seen.fetch_add(1, Ordering::Relaxed);
        match index {
            0 => {
                assert_eq!(frame.history_identity, None);
                assert!(matches!(frame.request, ReaderHistoryRequest::Identity));
                Action::json(
                    "200 OK",
                    reply(
                        &expected_binding,
                        Ok(ReaderHistoryReply::Identity(expected_identity.clone())),
                    ),
                )
            }
            1 => {
                assert_eq!(
                    frame.history_identity.as_deref(),
                    Some(expected_binding.as_str())
                );
                let ReaderHistoryRequest::Sessions { query } = frame.request else {
                    panic!("expected roster request");
                };
                assert_eq!(query.harness_id.as_deref(), Some("harness.fixture"));
                assert_eq!(query.limit, 2);
                assert_eq!(query.snapshot_id, Some(snapshot));
                assert!(query.before.is_none());
                let page = SessionPage {
                    sessions: vec![SessionSummary {
                        harness_id: ExtensionId::parse("harness.fixture").unwrap(),
                        session_id: "session-1".into(),
                        observed_at_unix_ns: 123,
                        review_version: ReviewVersion {
                            receipt_sequence: 1,
                            retained_observations: 2,
                            read_incarnation: None,
                        },
                        lifecycle: None,
                        worker_lifecycles: Vec::new(),
                        worker_lifecycles_truncated: false,
                        parent_session_id: None,
                        relationship_kind: None,
                    }],
                    snapshot_id: snapshot,
                    next_before: Some(expected_cursor.clone()),
                    lifecycle_coverage_partial: false,
                };
                Action::json(
                    "200 OK",
                    reply(&expected_binding, Ok(ReaderHistoryReply::Sessions(page))),
                )
            }
            2 => {
                assert_eq!(
                    frame.history_identity.as_deref(),
                    Some(expected_binding.as_str())
                );
                let ReaderHistoryRequest::Sessions { query } = frame.request else {
                    panic!("expected roster page request");
                };
                assert_eq!(query.before.as_ref(), Some(&expected_cursor));
                assert_eq!(query.snapshot_id, Some(snapshot));
                let page = SessionPage {
                    snapshot_id: snapshot,
                    ..SessionPage::default()
                };
                Action::json(
                    "200 OK",
                    reply(&expected_binding, Ok(ReaderHistoryReply::Sessions(page))),
                )
            }
            3 => {
                assert_eq!(
                    frame.history_identity.as_deref(),
                    Some(expected_binding.as_str())
                );
                let ReaderHistoryRequest::History { query, selection } = frame.request else {
                    panic!("expected observation request");
                };
                assert_eq!(query.snapshot_id, Some(snapshot));
                assert_eq!(query.limit, 1);
                assert!(matches!(
                    selection,
                    NativeSelection::Projected {
                        projection: HistoryProjection::Mcp { query: Some(ref query) },
                        ..
                    } if query == "TOOLS/CALL"
                ));
                let row = Observation {
                    harness_id: ExtensionId::parse("harness.fixture").unwrap(),
                    event_id: "event-1".into(),
                    revision: 2,
                    identity: ObservationIdentity::session("session-1"),
                    observed_at_unix_ns: 42,
                    kind: ObservationKind::Activity {
                        category: "tool".into(),
                    },
                };
                let page = ObservationPage {
                    observations: vec![row],
                    has_more: true,
                    snapshot_id: snapshot,
                };
                Action::json(
                    "200 OK",
                    reply(&expected_binding, Ok(ReaderHistoryReply::History(page))),
                )
            }
            _ => panic!("unexpected extra client request"),
        }
    });
    let options = attach_options(server.address(), &tokens.path).unwrap();
    let store = RemoteStore::open(&options).unwrap();
    assert_eq!(store.read_binding(), binding);
    assert_eq!(store.workspace_history_identity(), Some(identity.clone()));
    let page = HistoryReader::query_sessions(
        &store,
        &SessionQuery {
            harness_id: Some("harness.fixture".into()),
            limit: 2,
            snapshot_id: Some(snapshot),
            before: None,
            session_keys: None,
        },
    )
    .unwrap();
    assert_eq!(page.sessions.len(), 1);
    assert_eq!(page.sessions[0].session_id, "session-1");
    assert_eq!(page.next_before.as_ref(), Some(&cursor));
    let next = HistoryReader::query_sessions(
        &store,
        &SessionQuery {
            harness_id: None,
            limit: 2,
            snapshot_id: Some(snapshot),
            before: page.next_before.clone(),
            session_keys: None,
        },
    )
    .unwrap();
    assert!(next.sessions.is_empty());
    assert_eq!(next.snapshot_id, snapshot);
    let observations = HistoryReader::query_projected_history(
        &store,
        &agenturm_kernel::ObservationQuery {
            harness_id: Some("harness.fixture".into()),
            session_id: Some("session-1".into()),
            before: None,
            snapshot_id: Some(snapshot),
            limit: 1,
        },
        &HistoryProjection::Mcp {
            query: Some("TOOLS/CALL".into()),
        },
        Some("turn-1"),
        None,
    )
    .unwrap();
    assert_eq!(observations.observations.len(), 1);
    assert_eq!(observations.snapshot_id, snapshot);
    assert_eq!(
        observations.older_position().unwrap().observed_at_unix_ns,
        42
    );
    assert_eq!(seen.load(Ordering::Relaxed), 4);
}

#[test]
fn older_history_reader_scans_failures_through_unchanged_exact_turn_requests() {
    use agenturm_kernel::retained_history::RetainedFindingMode;
    use agenturm_ui::{InvestigationKind, InvestigationRead, WorkAnchor, WorkResult};

    let token = "1".repeat(64);
    let tokens = TokenFile::new(&token);
    let marker = tokens.root.join("workspace");
    fs::write(&marker, "synthetic history marker").unwrap();
    let identity = "a".repeat(32);
    let binding = format!("{identity}:{}", "b".repeat(32));
    let snapshot: ReadSnapshot = format!("r1:{}:9", "b".repeat(32)).parse().unwrap();
    let newer: ReadSnapshot = format!("r1:{}:10", "b".repeat(32)).parse().unwrap();
    let seen = std::sync::Arc::new(AtomicU64::new(0));
    let handler_seen = std::sync::Arc::clone(&seen);
    let reply_identity = identity.clone();
    let server = FixtureServer::start(&token, move |request, _| {
        let frame = request_of(request);
        assert_eq!(frame.version, VERSION);
        let index = handler_seen.fetch_add(1, Ordering::Relaxed);
        if index == 0 {
            assert!(matches!(frame.request, ReaderHistoryRequest::Identity));
            return Action::json(
                "200 OK",
                reply(
                    &binding,
                    Ok(ReaderHistoryReply::Identity(reply_identity.clone())),
                ),
            );
        }
        assert_eq!(frame.history_identity.as_deref(), Some(binding.as_str()));
        let ReaderHistoryRequest::History { query, selection } = frame.request else {
            panic!("older reader only supports ordinary history requests here");
        };
        assert!(
            matches!(selection, NativeSelection::Worker { turn_id, worker_id }
            if turn_id == "shared-turn" && worker_id.as_deref() == Some("worker-a"))
        );
        assert_eq!(query.harness_id.as_deref(), Some("harness.fixture"));
        assert_eq!(query.session_id.as_deref(), Some("shared-session"));
        assert_eq!(query.snapshot_id, Some(snapshot));
        if index == 1 {
            assert!(query.before.is_none());
        } else {
            let before = query.before.unwrap();
            assert_eq!(before.event_id, "oldest-examined");
            assert_eq!(before.observed_at_unix_ns, 20);
            assert_eq!(before.snapshot_id, snapshot);
        }
        let row = |event: &str, time, result: &str| {
            let mut identity = ObservationIdentity::session("shared-session");
            identity.turn_id = Some("shared-turn".into());
            identity.worker_id = Some("worker-a".into());
            Observation {
                harness_id: ExtensionId::parse("harness.fixture").unwrap(),
                event_id: event.into(),
                revision: 0,
                identity,
                observed_at_unix_ns: time,
                kind: ObservationKind::Tool {
                    category: "shell".into(),
                    result: result.into(),
                    operation: None,
                },
            }
        };
        let result = match index {
            1 => Ok(ReaderHistoryReply::History(ObservationPage {
                observations: vec![
                    row("oldest-examined", 20, "succeeded"),
                    row("latest", 30, "succeeded"),
                ],
                has_more: true,
                snapshot_id: snapshot,
            })),
            2 => Ok(ReaderHistoryReply::History(ObservationPage {
                observations: vec![row("older-failure", 10, "failed")],
                has_more: false,
                snapshot_id: snapshot,
            })),
            3 => Err(ReadFailure::ExpiredSnapshot {
                minimum_snapshot_id: newer,
            }),
            _ => panic!("unexpected extra client request"),
        };
        Action::json("200 OK", reply(&binding, result))
    });
    let options = attach_options(server.address(), &tokens.path).unwrap();
    let store = RemoteStore::open(&options).unwrap();
    let mut request = InvestigationRead {
        kind: InvestigationKind::Failures,
        query: String::new(),
        owner: Some(WorkAnchor {
            source: "harness.fixture".into(),
            session: "shared-session".into(),
            worker: Some("worker-a".into()),
            turn: Some("shared-turn".into()),
        }),
        history_identity: Some(identity.clone()),
        snapshot_id: Some(snapshot),
        cursor: None,
        selected_history: None,
    };
    let search = |request: &InvestigationRead| {
        crate::investigate_cli::cockpit::failures(request, &store, &marker)
    };
    let WorkResult::Investigation(first) = search(&request).unwrap() else {
        panic!("expected first failure page");
    };
    assert_eq!(first.failure_mode, Some(RetainedFindingMode::BoundedScan));
    assert_eq!(first.inspected, 2);
    assert!(first.rows.is_empty());
    request.cursor = first.next_cursor;
    assert!(request.cursor.is_some());
    request.owner.as_mut().unwrap().worker = Some("worker-b".into());
    assert!(search(&request).err().unwrap().contains("another query"));
    request.owner.as_mut().unwrap().worker = Some("worker-a".into());
    request.snapshot_id = Some(newer);
    assert!(
        search(&request)
            .err()
            .unwrap()
            .contains("selected history snapshot")
    );
    request.snapshot_id = Some(snapshot);
    request.history_identity = Some("f".repeat(32));
    assert!(search(&request).err().unwrap().contains("history changed"));
    request.history_identity = Some(identity);
    assert_eq!(seen.load(Ordering::Relaxed), 2);

    let WorkResult::Investigation(second) = search(&request).unwrap() else {
        panic!("expected continued failure page");
    };
    assert_eq!(second.snapshot_id, snapshot);
    assert_eq!(second.rows[0].position.event_id, "older-failure");
    assert!(second.next_cursor.is_none());
    assert!(
        search(&request)
            .err()
            .unwrap()
            .to_lowercase()
            .contains("expired")
    );
    assert_eq!(seen.load(Ordering::Relaxed), 4);
}

#[test]
fn stale_history_identity_invalidates_existing_read_and_open_rejects_changed_identity() {
    let token = "1".repeat(64);
    let tokens = TokenFile::new(&token);
    let identity = "a".repeat(32);
    let binding = format!("{identity}:{}", "b".repeat(32));
    let changed_incarnation = format!("{identity}:{}", "c".repeat(32));
    let changed_identity = format!("{}:{}", "d".repeat(32), "b".repeat(32));
    let server_binding = binding.clone();
    let server_identity = identity.clone();
    let server_changed_incarnation = changed_incarnation.clone();
    let server_changed_identity = changed_identity.clone();
    let server = FixtureServer::start(&token, move |request, index| {
        let frame = request_of(request);
        match (index, frame.request) {
            (0, ReaderHistoryRequest::Identity) => Action::json(
                "200 OK",
                reply(
                    &server_binding,
                    Ok(ReaderHistoryReply::Identity(server_identity.clone())),
                ),
            ),
            (1, ReaderHistoryRequest::Sessions { .. }) => Action::json(
                "200 OK",
                reply(
                    &server_binding,
                    Ok(ReaderHistoryReply::Sessions(SessionPage::default())),
                ),
            ),
            (2, ReaderHistoryRequest::Sessions { .. }) => Action::json(
                "200 OK",
                reply(
                    &server_changed_incarnation,
                    Ok(ReaderHistoryReply::Sessions(SessionPage::default())),
                ),
            ),
            (3, ReaderHistoryRequest::Sessions { .. }) => Action::json(
                "200 OK",
                reply(
                    &server_changed_identity,
                    Ok(ReaderHistoryReply::Sessions(SessionPage::default())),
                ),
            ),
            (4, ReaderHistoryRequest::Sessions { .. }) => Action::json(
                "200 OK",
                reply(&server_changed_identity, Err(ReadFailure::HistoryReplaced)),
            ),
            _ => panic!("unexpected request sequence"),
        }
    });
    let options = attach_options(server.address(), &tokens.path).unwrap();
    let store = RemoteStore::open(&options).unwrap();
    let query = SessionQuery::latest(1);
    HistoryReader::query_sessions(&store, &query).unwrap();
    assert_eq!(
        HistoryReader::query_sessions(&store, &query).unwrap_err(),
        "History was restored or replaced. Open a new read."
    );
    assert_eq!(
        HistoryReader::query_sessions(&store, &query).unwrap_err(),
        "History receiver identity changed"
    );
    assert_eq!(
        HistoryReader::query_sessions(&store, &query).unwrap_err(),
        "History receiver identity changed"
    );
    drop(server);

    let mismatched_binding = FixtureServer::start(&token, {
        let binding = binding.clone();
        move |request, _| {
            let frame = request_of(request);
            assert!(matches!(frame.request, ReaderHistoryRequest::Identity));
            Action::json(
                "200 OK",
                reply(&binding, Ok(ReaderHistoryReply::Identity("e".repeat(32)))),
            )
        }
    });
    let options = attach_options(mismatched_binding.address(), &tokens.path).unwrap();
    assert_eq!(
        RemoteStore::open(&options).err().unwrap(),
        "History receiver identity changed"
    );
    drop(mismatched_binding);

    // A fresh attach binds to the receiver's new identity; the old store still
    // rejects replies carrying that identity above.
    let new_identity = "d".repeat(32);
    let new_binding = format!("{new_identity}:{}", "b".repeat(32));
    let new_server = FixtureServer::start(&token, {
        let binding = new_binding.clone();
        let identity = new_identity.clone();
        move |request, _| {
            let frame = request_of(request);
            assert!(matches!(frame.request, ReaderHistoryRequest::Identity));
            Action::json(
                "200 OK",
                reply(&binding, Ok(ReaderHistoryReply::Identity(identity.clone()))),
            )
        }
    });
    let options = attach_options(new_server.address(), &tokens.path).unwrap();
    let fresh = RemoteStore::open(&options).unwrap();
    assert_eq!(fresh.read_binding(), new_binding);
    assert_eq!(
        fresh.workspace_history_identity(),
        Some(new_identity.clone())
    );
}

#[test]
fn wrong_token_malformed_reply_denied_access_and_dropped_response_fail_safely() {
    let token = "1".repeat(64);
    let wrong_token = "2".repeat(64);
    let tokens = TokenFile::new(&token);
    let wrong_tokens = TokenFile::new(&wrong_token);
    let identity = "a".repeat(32);
    let binding = format!("{identity}:{}", "b".repeat(32));

    let server = FixtureServer::start(&token, move |_, _| {
        panic!("unauthenticated request must not reach the handler")
    });
    let options = attach_options(server.address(), &wrong_tokens.path).unwrap();
    assert_eq!(
        RemoteStore::open(&options).err().unwrap(),
        "History receiver denied the bearer token"
    );
    drop(server);

    let malformed = FixtureServer::start(&token, {
        let binding = binding.clone();
        move |_, index| {
            if index == 0 {
                Action::json(
                    "200 OK",
                    reply(&binding, Ok(ReaderHistoryReply::Identity("a".repeat(32)))),
                )
            } else {
                Action::Raw {
                    status: "200 OK",
                    content_type: Some("application/json"),
                    body: b"{not json".to_vec(),
                }
            }
        }
    });
    let options = attach_options(malformed.address(), &tokens.path).unwrap();
    let store = RemoteStore::open(&options).unwrap();
    assert_eq!(
        HistoryReader::query_sessions(&store, &SessionQuery::latest(1)).unwrap_err(),
        "Invalid history receiver response"
    );
    drop(malformed);

    let missing_content_type = FixtureServer::start(&token, {
        let binding = binding.clone();
        move |_, _| Action::Raw {
            status: "200 OK",
            content_type: None,
            body: reply(&binding, Ok(ReaderHistoryReply::Identity("a".repeat(32)))),
        }
    });
    let options = attach_options(missing_content_type.address(), &tokens.path).unwrap();
    assert_eq!(
        RemoteStore::open(&options).err().unwrap(),
        "History receiver sent an invalid or slow response"
    );
    drop(missing_content_type);

    let oversized = FixtureServer::start(&token, |_, _| Action::OverLimit {
        status: "200 OK",
        length: super::super::http::MAX_REPLY + 1,
    });
    let options = attach_options(oversized.address(), &tokens.path).unwrap();
    assert_eq!(
        RemoteStore::open(&options).err().unwrap(),
        "History receiver sent an invalid or slow response"
    );
    drop(oversized);

    let incompatible = FixtureServer::start(&token, {
        let binding = binding.clone();
        move |_, _| {
            let mut value: serde_json::Value = serde_json::from_slice(&reply(
                &binding,
                Ok(ReaderHistoryReply::Identity("a".repeat(32))),
            ))
            .unwrap();
            value["version"] = json!(2);
            Action::json("200 OK", serde_json::to_vec(&value).unwrap())
        }
    });
    let options = attach_options(incompatible.address(), &tokens.path).unwrap();
    assert_eq!(
        RemoteStore::open(&options).err().unwrap(),
        "Incompatible history receiver identity or protocol"
    );
    drop(incompatible);

    let invalid_identity = FixtureServer::start(&token, {
        let binding = binding.clone();
        move |_, _| {
            Action::json(
                "200 OK",
                reply(&binding, Ok(ReaderHistoryReply::Identity("bad".into()))),
            )
        }
    });
    let options = attach_options(invalid_identity.address(), &tokens.path).unwrap();
    assert_eq!(
        RemoteStore::open(&options).err().unwrap(),
        "History receiver identity changed"
    );
    drop(invalid_identity);

    let denied = FixtureServer::start(&token, {
        let binding = binding.clone();
        move |_, index| {
            if index == 0 {
                Action::json(
                    "200 OK",
                    reply(&binding, Ok(ReaderHistoryReply::Identity("a".repeat(32)))),
                )
            } else {
                Action::json("200 OK", reply(&binding, Err(ReadFailure::Unauthorized)))
            }
        }
    });
    let options = attach_options(denied.address(), &tokens.path).unwrap();
    let store = RemoteStore::open(&options).unwrap();
    assert_eq!(
        HistoryReader::query_sessions(&store, &SessionQuery::latest(1)).unwrap_err(),
        "History scope is outside the receiver grant"
    );
    drop(denied);

    let dropped = FixtureServer::start(&token, {
        let binding = binding.clone();
        move |_, index| {
            if index == 0 {
                Action::json(
                    "200 OK",
                    reply(&binding, Ok(ReaderHistoryReply::Identity("a".repeat(32)))),
                )
            } else {
                Action::Drop
            }
        }
    });
    let options = attach_options(dropped.address(), &tokens.path).unwrap();
    let store = RemoteStore::open(&options).unwrap();
    assert_eq!(
        HistoryReader::query_sessions(&store, &SessionQuery::latest(1)).unwrap_err(),
        "History receiver sent an invalid or slow response"
    );
    drop(dropped);

    let partial = FixtureServer::start(&token, {
        let binding = binding.clone();
        move |_, index| {
            if index == 0 {
                Action::json(
                    "200 OK",
                    reply(&binding, Ok(ReaderHistoryReply::Identity("a".repeat(32)))),
                )
            } else {
                Action::Partial {
                    status: "200 OK",
                    body: reply(
                        &binding,
                        Ok(ReaderHistoryReply::Sessions(SessionPage::default())),
                    ),
                    send: 4,
                }
            }
        }
    });
    let options = attach_options(partial.address(), &tokens.path).unwrap();
    let store = RemoteStore::open(&options).unwrap();
    assert_eq!(
        HistoryReader::query_sessions(&store, &SessionQuery::latest(1)).unwrap_err(),
        "History receiver response was incomplete"
    );
}

#[test]
fn slow_reply_is_bounded_by_io_budget() {
    let token = "1".repeat(64);
    let tokens = TokenFile::new(&token);
    let server = FixtureServer::start(&token, |_, _| Action::Stall);
    let options = attach_options(server.address(), &tokens.path).unwrap();
    let started = Instant::now();
    assert_eq!(
        RemoteStore::open(&options).err().unwrap(),
        "History receiver sent an invalid or slow response"
    );
    assert!(started.elapsed() >= std::time::Duration::from_secs(4));
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
}

#[test]
fn reconnect_after_a_dropped_response_and_a_new_attach_preserve_identity() {
    let token = "1".repeat(64);
    let tokens = TokenFile::new(&token);
    let identity = "a".repeat(32);
    let binding = format!("{identity}:{}", "b".repeat(32));
    let server = FixtureServer::start(&token, {
        let binding = binding.clone();
        let identity = identity.clone();
        move |request, index| {
            let frame = request_of(request);
            match frame.request {
                ReaderHistoryRequest::Identity => Action::json(
                    "200 OK",
                    reply(&binding, Ok(ReaderHistoryReply::Identity(identity.clone()))),
                ),
                ReaderHistoryRequest::Sessions { .. } if index == 1 => Action::Drop,
                ReaderHistoryRequest::Sessions { .. } => Action::json(
                    "200 OK",
                    reply(
                        &binding,
                        Ok(ReaderHistoryReply::Sessions(SessionPage::default())),
                    ),
                ),
                _ => panic!("unexpected request"),
            }
        }
    });
    let options = attach_options(server.address(), &tokens.path).unwrap();
    let store = RemoteStore::open(&options).unwrap();
    let query = SessionQuery::latest(1);
    assert_eq!(
        HistoryReader::query_sessions(&store, &query).unwrap_err(),
        "History receiver sent an invalid or slow response"
    );
    HistoryReader::query_sessions(&store, &query).unwrap();
    let reopened = RemoteStore::open(&options).unwrap();
    assert_eq!(reopened.read_binding(), binding);
    HistoryReader::query_sessions(&reopened, &query).unwrap();
}

#[test]
fn remote_store_exposes_no_local_host_metrics_or_private_operations() {
    let token = "1".repeat(64);
    let tokens = TokenFile::new(&token);
    let identity = "a".repeat(32);
    let binding = format!("{identity}:{}", "b".repeat(32));
    let server = FixtureServer::start(&token, {
        let binding = binding.clone();
        let identity = identity.clone();
        move |request, _| {
            let frame = request_of(request);
            match frame.request {
                ReaderHistoryRequest::Identity => {
                    assert_eq!(frame.history_identity, None);
                    Action::json(
                        "200 OK",
                        reply(&binding, Ok(ReaderHistoryReply::Identity(identity.clone()))),
                    )
                }
                ReaderHistoryRequest::HostHistory { .. } => {
                    assert_eq!(frame.history_identity.as_deref(), Some(binding.as_str()));
                    Action::json(
                        "200 OK",
                        reply(&binding, Err(ReadFailure::HostHistoryDisabled)),
                    )
                }
                ReaderHistoryRequest::HostInventory { .. } => {
                    assert_eq!(frame.history_identity.as_deref(), Some(binding.as_str()));
                    Action::json(
                        "200 OK",
                        reply(
                            &binding,
                            Ok(ReaderHistoryReply::HostInventory(ObservationPage::default())),
                        ),
                    )
                }
                _ => panic!("unexpected request from a local-only operation"),
            }
        }
    });
    let options = attach_options(server.address(), &tokens.path).unwrap();
    let store = RemoteStore::open(&options).unwrap();
    assert!(!store.local_host_data());
    assert!(!store.allows_private_capture());
    assert_eq!(
        store.finding_capture_access(),
        crate::findings::FindingCaptureAccess::RecordedMetadataOnly
    );
    assert!(store.private_telemetry_history().is_none());
    assert!(store.session_title_store().is_none());
    assert_eq!(
        ObservationStore::source_cursor(&store, "otlp.fixture").unwrap_err(),
        "History receiver attachment is read-only"
    );
    let mut store = store;
    assert_eq!(
        ObservationStore::commit(&mut store, "otlp.fixture", None, "checkpoint", &[]).unwrap_err(),
        "History receiver attachment is read-only"
    );
    assert_eq!(
        HistoryReader::query_host_history(&store, &ObservationQuery::latest(1)).unwrap_err(),
        "Recorded Host history is disabled. The receiver can enable it with --include-host."
    );
    assert!(
        HistoryReader::query_host_inventory(&store)
            .unwrap()
            .observations
            .is_empty()
    );
}

#[test]
fn remote_review_reads_exact_turn_from_the_protocol_fixture_without_local_history() {
    let token = "1".repeat(64);
    let tokens = TokenFile::new(&token);
    let identity = "a".repeat(32);
    let binding = format!("{identity}:{}", "b".repeat(32));
    let snapshot = ReadSnapshot::from(11);
    let server = FixtureServer::start(&token, {
        let binding = binding.clone();
        let identity = identity.clone();
        move |request, _| {
            let frame = request_of(request);
            assert_eq!(frame.version, VERSION);
            match frame.request {
                ReaderHistoryRequest::Identity => {
                    assert_eq!(frame.history_identity, None);
                    Action::json(
                        "200 OK",
                        reply(&binding, Ok(ReaderHistoryReply::Identity(identity.clone()))),
                    )
                }
                ReaderHistoryRequest::History { query, selection } => {
                    assert_eq!(frame.history_identity.as_deref(), Some(binding.as_str()));
                    assert_eq!(query.harness_id.as_deref(), Some("harness.fixture"));
                    assert_eq!(query.session_id.as_deref(), Some("session-exact"));
                    assert_eq!(query.snapshot_id, None);
                    assert_eq!(query.limit, 8);
                    assert!(matches!(
                        selection,
                        NativeSelection::Worker {
                            turn_id,
                            worker_id: None,
                        } if turn_id == "turn-exact"
                    ));
                    let row = Observation {
                        harness_id: ExtensionId::parse("harness.fixture").unwrap(),
                        event_id: "event-1".into(),
                        revision: 0,
                        identity: ObservationIdentity::session("session-exact"),
                        observed_at_unix_ns: 42,
                        kind: ObservationKind::Activity {
                            category: "tool".into(),
                        },
                    };
                    Action::json(
                        "200 OK",
                        reply(
                            &binding,
                            Ok(ReaderHistoryReply::History(ObservationPage {
                                observations: vec![row],
                                has_more: false,
                                snapshot_id: snapshot,
                            })),
                        ),
                    )
                }
                _ => panic!("unexpected review request"),
            }
        }
    });
    let endpoint = format!("http://{}", server.address());
    let token_path = tokens.path.to_string_lossy().into_owned();
    let command = crate::remote_review::parse(&[
        "--endpoint".into(),
        endpoint,
        "--token-file".into(),
        token_path,
        "--harness-id".into(),
        "harness.fixture".into(),
        "--session-id".into(),
        "session-exact".into(),
        "--turn-id".into(),
        "turn-exact".into(),
        "--format".into(),
        "json".into(),
        "--limit".into(),
        "8".into(),
    ])
    .unwrap();
    let crate::Command::RemoteReview(options) = command else {
        panic!("expected remote review command");
    };
    let output = crate::execute_remote_review(&options).unwrap();
    let value: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(value["history_identity"], identity);
    assert_eq!(value["format"], "agenturm-review-receipt/1");
    assert_eq!(value["scope"]["source_id"], "harness.fixture");
    assert_eq!(value["scope"]["session_id"], "session-exact");
    assert_eq!(value["scope"]["turn_id"], "turn-exact");
}

#[test]
fn command_parsing_routes_an_endpoint_cockpit_without_a_local_database() {
    let command = crate::parse_command(&[
        "cockpit".into(),
        "--endpoint".into(),
        "http://127.0.0.1:4318".into(),
        "--token-file".into(),
        "receiver.token".into(),
    ])
    .unwrap();
    assert!(matches!(command, crate::Command::RemoteCockpit(_)));
    assert!(
        crate::parse_command(&[
            "cockpit".into(),
            "--endpoint".into(),
            "http://127.0.0.1:4318".into(),
            "--token-file".into(),
            "receiver.token".into(),
            "--db".into(),
            "history.sqlite".into(),
        ])
        .is_err()
    );
}

#[test]
fn attach_options_parse_the_explicit_route_file() {
    let options = parse(&[
        "--endpoint".into(),
        "http://127.0.0.1:4318".into(),
        "--token-file".into(),
        "receiver.token".into(),
        "--route-file".into(),
        "route.txt".into(),
    ])
    .unwrap();
    assert_eq!(
        options.route_file().map(Path::new),
        Some(Path::new("route.txt"))
    );
    assert!(!options.is_python());
    let plain = parse(&[
        "--endpoint".into(),
        "http://127.0.0.1:4318".into(),
        "--token-file".into(),
        "receiver.token".into(),
    ])
    .unwrap();
    assert!(plain.route_file().is_none());
    assert!(
        parse(&[
            "--endpoint".into(),
            "http://127.0.0.1:4318".into(),
            "--token-file".into(),
            "receiver.token".into(),
            "--route-file".into(),
            "route.txt".into(),
            "--route-file".into(),
            "route.txt".into(),
        ])
        .is_err()
    );
    assert!(
        parse(&[
            "--endpoint".into(),
            "http://127.0.0.1:4318".into(),
            "--token-file".into(),
            "receiver.token".into(),
            "--route-file".into(),
        ])
        .is_err()
    );
    assert!(
        parse(&[
            "--endpoint".into(),
            "http://127.0.0.1:4318".into(),
            "--token-file".into(),
            "receiver.token".into(),
            "--route-file".into(),
            "route.txt".into(),
            "--receiver-protocol".into(),
            PYTHON_PROTOCOL.into(),
        ])
        .is_err()
    );
}

#[test]
fn saved_route_options_are_unambiguous_and_native_only() {
    let base = || {
        vec![
            "--endpoint".into(),
            "http://127.0.0.1:4318".into(),
            "--token-file".into(),
            "receiver.token".into(),
        ]
    };

    let mut save = base();
    save.extend([
        "--route-file".into(),
        "route.txt".into(),
        "--save-route".into(),
    ]);
    let options = parse(&save).unwrap();
    assert_eq!(options.route_file(), Some(Path::new("route.txt")));
    assert!(options.save_route());
    assert!(!options.forget_route());

    let mut forget = base();
    forget.push("--forget-route".into());
    let options = parse(&forget).unwrap();
    assert!(options.forget_route());
    assert!(options.route_file().is_none());

    let forget_without_token = parse(&[
        "--endpoint".into(),
        "http://127.0.0.1:1".into(),
        "--forget-route".into(),
    ])
    .unwrap();
    assert!(forget_without_token.forget_route());
    assert!(forget_without_token.token_file().is_none());

    let mut save_without_file = base();
    save_without_file.push("--save-route".into());
    assert!(parse(&save_without_file).is_err());

    let mut save_and_forget = base();
    save_and_forget.extend([
        "--route-file".into(),
        "route.txt".into(),
        "--save-route".into(),
        "--forget-route".into(),
    ]);
    assert!(parse(&save_and_forget).is_err());

    let mut python_save = base();
    python_save.extend([
        "--route-file".into(),
        "route.txt".into(),
        "--save-route".into(),
        "--receiver-protocol".into(),
        PYTHON_PROTOCOL.into(),
    ]);
    assert!(matches!(parse(&python_save), Err(error) if error.contains("native receiver")));

    let mut python_forget = base();
    python_forget.extend([
        "--forget-route".into(),
        "--receiver-protocol".into(),
        PYTHON_PROTOCOL.into(),
    ]);
    assert!(matches!(parse(&python_forget), Err(error) if error.contains("native receiver")));
}

#[test]
fn pending_request_fallback_requires_a_verified_binding() {
    let token = "1".repeat(64);
    let tokens = TokenFile::new(&token);
    let identity = "a".repeat(32);
    let binding = format!("{identity}:{}", "b".repeat(32));
    let stale = format!("{identity}:{}", "c".repeat(32));
    let query = RequestQuery {
        source_id: None,
        session_id: None,
        snapshot_id: None,
        after: None,
        limit: 1,
    };
    let page = RequestPage {
        pending: Vec::new(),
        snapshot_id: Default::default(),
        next: None,
        partial: true,
    };
    for (replies, expected) in [
        (
            vec![
                (
                    "400 Bad Request",
                    r#"{"error":"400 Bad Request"}"#.to_owned(),
                ),
                (
                    "200 OK",
                    String::from_utf8(reply(
                        &binding,
                        Ok(ReaderHistoryReply::Identity(identity.clone())),
                    ))
                    .unwrap(),
                ),
            ],
            Ok(None),
        ),
        (
            vec![
                (
                    "400 Bad Request",
                    r#"{"error":"400 Bad Request"}"#.to_owned(),
                ),
                (
                    "200 OK",
                    String::from_utf8(reply(&stale, Err(ReadFailure::SnapshotReplaced))).unwrap(),
                ),
            ],
            Err(super::transport::read_error(ReadFailure::SnapshotReplaced)),
        ),
        (
            vec![(
                "200 OK",
                String::from_utf8(reply(&binding, Err(ReadFailure::Unauthorized))).unwrap(),
            )],
            Err(super::transport::read_error(ReadFailure::Unauthorized)),
        ),
        (
            vec![(
                "200 OK",
                String::from_utf8(reply(&binding, Err(ReadFailure::InvalidRequest))).unwrap(),
            )],
            Err(super::transport::read_error(ReadFailure::InvalidRequest)),
        ),
        (
            vec![(
                "200 OK",
                String::from_utf8(reply(
                    &binding,
                    Ok(ReaderHistoryReply::PendingRequests(None)),
                ))
                .unwrap(),
            )],
            Ok(None),
        ),
        (
            vec![(
                "200 OK",
                String::from_utf8(reply(
                    &binding,
                    Ok(ReaderHistoryReply::PendingRequests(Some(page.clone()))),
                ))
                .unwrap(),
            )],
            Ok(Some(page)),
        ),
    ] {
        let server_binding = binding.clone();
        let server = FixtureServer::start(&token, move |request, index| {
            let frame = request_of(request);
            assert_eq!(
                frame.history_identity.as_deref(),
                Some(server_binding.as_str())
            );
            match (index, frame.request) {
                (0, ReaderHistoryRequest::PendingRequests { .. })
                | (1, ReaderHistoryRequest::Identity) => {}
                _ => panic!("Unexpected request while checking fallback"),
            }
            let (status, body) = replies[index].clone();
            Action::Raw {
                status,
                content_type: Some("application/json"),
                body: body.into_bytes(),
            }
        });
        let options = attach_options(server.address(), &tokens.path).unwrap();
        let store = RemoteStore {
            endpoint: options.endpoint,
            token: token::ProducerToken::from_file(&tokens.path).unwrap(),
            identity: identity.clone(),
            read_binding: binding.clone(),
        };
        assert_eq!(
            HistoryReader::query_pending_requests(&store, &query),
            expected
        );
    }
}
