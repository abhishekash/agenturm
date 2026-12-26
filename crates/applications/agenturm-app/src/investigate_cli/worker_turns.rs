//! Discover selectable turns without widening the selected worker's scope.

use agenturm_kernel::{ExtensionId, ObservationQuery, ReadSnapshot};
use agenturm_ui::{WorkAnchor, WorkResult};

pub(crate) fn read(
    store: &impl crate::HistoryReader,
    owner: WorkAnchor,
    snapshot_id: ReadSnapshot,
    history_identity: Option<String>,
) -> Result<WorkResult, String> {
    let worker = owner
        .worker
        .as_deref()
        .filter(|worker| !worker.is_empty() && owner.turn.is_none())
        .ok_or("Select a worker before choosing an investigation turn")?;
    let source = ExtensionId::parse(&owner.source).map_err(|_| "Invalid investigation source")?;
    const HISTORY_CHANGED: &str = "Investigation history changed. Select fresh evidence.";
    if history_identity != store.workspace_history_identity() {
        return Err(HISTORY_CHANGED.into());
    }
    let query = ObservationQuery {
        harness_id: Some(source.as_str().into()),
        session_id: Some(owner.session.clone()),
        snapshot_id: Some(snapshot_id),
        before: None,
        limit: crate::INSPECT_PAGE_SIZE,
    };
    let page = store
        .query_worker_observations(&query, Some(worker))
        .map_err(|error| format!("Could not read exact worker turns: {error}"))?;
    if page.snapshot_id != snapshot_id || history_identity != store.workspace_history_identity() {
        return Err(HISTORY_CHANGED.into());
    }
    if page.observations.iter().any(|row| {
        row.harness_id != source
            || row.identity.session_id.as_deref() != Some(&owner.session)
            || row.identity.worker_id.as_deref() != Some(worker)
    }) {
        return Err("Turn response did not match the selected worker".into());
    }
    Ok(WorkResult::InvestigationTurns {
        turns: crate::inspector_activity::recorded_turns(&page.observations, snapshot_id),
        has_more: page.has_more,
    })
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use agenturm_kernel::{Observation, ObservationIdentity, ObservationKind, ObservationStore};
    use agenturm_store::Store;
    use agenturm_ui::{InvestigationKind, InvestigationRead, WorkCommand};
    use std::sync::atomic::AtomicBool;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn investigation_worker_turns_and_results_stay_exact_at_the_selected_snapshot() {
        let directory = std::env::temp_dir().join(format!(
            "agenturm-investigation-worker-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&directory).unwrap();
        let db = directory.join("history.sqlite");
        let mut writer = Store::open_collector(&db).unwrap();
        let source = ExtensionId::parse("harness.fixture").unwrap();
        let sibling_source = ExtensionId::parse("harness.fixture.sibling").unwrap();
        let failure = |source: &ExtensionId,
                       session: &str,
                       worker: Option<&str>,
                       turn: Option<&str>,
                       event: &str| {
            let mut identity = ObservationIdentity::session(session);
            identity.worker_id = worker.map(str::to_owned);
            identity.turn_id = turn.map(str::to_owned);
            Observation {
                harness_id: source.clone(),
                event_id: event.into(),
                identity,
                revision: 0,
                observed_at_unix_ns: 100,
                kind: ObservationKind::Tool {
                    category: "shell".into(),
                    result: "failed".into(),
                },
            }
        };
        let reused = Some("reused-turn");
        writer
            .commit(
                source.as_str(),
                None,
                "first",
                &[
                    failure(&source, "shared", Some("amber"), reused, "amber-failure"),
                    failure(&source, "shared", Some("blue"), reused, "blue-failure"),
                    failure(&source, "shared", None, reused, "workerless-failure"),
                    failure(
                        &source,
                        "shared",
                        Some("turnless"),
                        None,
                        "turnless-failure",
                    ),
                    failure(&source, "other", Some("amber"), reused, "other-session"),
                ],
            )
            .unwrap();
        writer
            .commit(
                sibling_source.as_str(),
                None,
                "first",
                &[failure(
                    &sibling_source,
                    "shared",
                    Some("amber"),
                    reused,
                    "other-source",
                )],
            )
            .unwrap();
        let snapshot_id = writer
            .query_observations(&ObservationQuery::latest(1))
            .unwrap()
            .snapshot_id;
        writer
            .commit(
                source.as_str(),
                Some("first"),
                "later",
                &[
                    failure(
                        &source,
                        "shared",
                        Some("amber"),
                        Some("late-turn"),
                        "late-turn",
                    ),
                    failure(&source, "shared", Some("amber"), reused, "late-failure"),
                ],
            )
            .unwrap();

        let history_identity = Some(writer.history_identity().unwrap());
        let execute = |command| {
            crate::cockpit_workflows::execute(&writer, &db, command, None, &AtomicBool::new(false))
        };
        let owner = |worker: &str| WorkAnchor {
            source: source.as_str().into(),
            session: "shared".into(),
            worker: Some(worker.into()),
            turn: None,
        };
        for (worker, event) in [("amber", "amber-failure"), ("blue", "blue-failure")] {
            let owner = owner(worker);
            let WorkResult::InvestigationTurns { turns, has_more } =
                execute(WorkCommand::InvestigationTurns {
                    owner: owner.clone(),
                    snapshot_id,
                    history_identity: history_identity.clone(),
                })
                .unwrap()
            else {
                panic!("expected recorded worker turns");
            };
            assert!(!has_more);
            let [turn] = turns.as_slice() else {
                panic!("expected one exact turn: {turns:?}")
            };
            assert_eq!(turn.turn_id, "reused-turn");
            assert_eq!(turn.worker_id, owner.worker);
            assert_eq!(turn.snapshot_id, snapshot_id);
            let WorkResult::Investigation(page) =
                execute(WorkCommand::Investigate(Box::new(InvestigationRead {
                    kind: InvestigationKind::Failures,
                    query: String::new(),
                    owner: Some(WorkAnchor {
                        turn: Some(turn.turn_id.clone()),
                        ..owner
                    }),
                    snapshot_id: Some(snapshot_id),
                    history_identity: history_identity.clone(),
                    cursor: None,
                    selected_history: None,
                })))
                .unwrap()
            else {
                panic!("expected exact failure results");
            };
            let [row] = page.rows.as_slice() else {
                panic!("expected just {event}")
            };
            assert_eq!(row.position.event_id, event);
            assert_eq!(row.worker.as_deref(), Some(worker));
            assert_eq!(row.turn.as_deref(), reused);
            assert_eq!(page.snapshot_id, snapshot_id);
        }
        assert!(matches!(
            execute(WorkCommand::InvestigationTurns {
                owner: owner("turnless"),
                snapshot_id,
                history_identity,
            }),
            Ok(WorkResult::InvestigationTurns { turns, has_more: false }) if turns.is_empty()
        ));
        assert!(matches!(
            execute(WorkCommand::InvestigationTurns {
                owner: owner("amber"),
                snapshot_id,
                history_identity: Some("replaced-history".into()),
            }),
            Err(error) if error.contains("history changed")
        ));
        drop(writer);
        std::fs::remove_dir_all(directory).unwrap();
    }
}
