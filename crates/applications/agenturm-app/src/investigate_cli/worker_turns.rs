//! Discover selectable turns without widening the selected worker's scope.

use super::history::{HISTORY_CHANGED, validate_failure_history};
use agenturm_kernel::{
    ExtensionId, ObservationPosition, ObservationQuery, ObservationStore, ReadSnapshot,
};
use agenturm_ui::{SelectedHistory, WorkAnchor, WorkResult};
use std::path::Path;

pub(crate) trait TurnReader: ObservationStore {
    fn workspace_history_identity(&self) -> Option<String>;
}

impl<T: crate::HistoryReader> TurnReader for T {
    fn workspace_history_identity(&self) -> Option<String> {
        crate::HistoryReader::workspace_history_identity(self)
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn read(
    store: &impl TurnReader,
    owner: WorkAnchor,
    snapshot_id: ReadSnapshot,
    history_identity: Option<String>,
    selected_history: Option<SelectedHistory>,
    before: Option<ObservationPosition>,
    workspace: &Path,
) -> Result<WorkResult, String> {
    let worker = owner
        .worker
        .as_deref()
        .filter(|worker| !worker.is_empty() && owner.turn.is_none())
        .ok_or("Select a worker before choosing an investigation turn")?;
    let source = ExtensionId::parse(&owner.source).map_err(|_| "Invalid investigation source")?;
    validate_failure_history(
        history_identity.as_deref(),
        store.workspace_history_identity().as_deref(),
        selected_history.as_ref(),
        Some(snapshot_id),
        workspace,
    )?;
    if let Some(before) = &before
        && (before.harness_id != owner.source
            || before.snapshot_id != snapshot_id
            || before.event_id.is_empty())
    {
        return Err("Invalid worker turn continuation cursor".into());
    }
    let query = ObservationQuery {
        harness_id: Some(source.as_str().into()),
        session_id: Some(owner.session.clone()),
        snapshot_id: Some(snapshot_id),
        before,
        limit: crate::INSPECT_PAGE_SIZE,
    };
    let page = store
        .query_worker_observations(&query, Some(worker))
        .map_err(|error| format!("Could not read exact worker turns: {error}"))?;
    validate_failure_history(
        history_identity.as_deref(),
        store.workspace_history_identity().as_deref(),
        selected_history.as_ref(),
        Some(snapshot_id),
        workspace,
    )?;
    if page.snapshot_id != snapshot_id
        || (selected_history.is_none() && history_identity != store.workspace_history_identity())
    {
        return Err(HISTORY_CHANGED.into());
    }
    if page.observations.iter().any(|row| {
        row.harness_id != source
            || row.identity.session_id.as_deref() != Some(&owner.session)
            || row.identity.worker_id.as_deref() != Some(worker)
    }) {
        return Err("Turn response did not match the selected worker".into());
    }
    let turns = crate::inspector_activity::recorded_turns(&page.observations, snapshot_id);
    let next_before = page.older_position();
    Ok(WorkResult::InvestigationTurns {
        turns,
        has_more: page.has_more,
        next_before,
    })
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use crate::investigate_cli::history::SELECTED_HISTORY_CHANGED;
    use agenturm_kernel::{
        Observation, ObservationIdentity, ObservationKind, ObservationPage, StoreCommit,
    };
    use agenturm_store::Store;
    use agenturm_ui::{InvestigationKind, InvestigationRead, WorkCommand};
    use std::collections::BTreeSet;
    use std::io::Write;
    use std::sync::atomic::AtomicBool;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scratch(label: &str) -> std::path::PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "agenturm-investigation-worker-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&directory).unwrap();
        directory
    }

    fn failure(
        source: &ExtensionId,
        session: &str,
        worker: Option<&str>,
        turn: Option<&str>,
        event: &str,
    ) -> Observation {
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
                operation: None,
            },
        }
    }

    #[test]
    fn investigation_worker_turns_and_results_stay_exact_at_the_selected_snapshot() {
        let directory = scratch("exact");
        let db = directory.join("history.sqlite");
        let mut writer = Store::open_collector(&db).unwrap();
        let source = ExtensionId::parse("harness.fixture").unwrap();
        let sibling_source = ExtensionId::parse("harness.fixture.sibling").unwrap();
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
            let WorkResult::InvestigationTurns {
                turns,
                has_more,
                next_before,
            } = execute(WorkCommand::InvestigationTurns {
                owner: owner.clone(),
                snapshot_id,
                history_identity: history_identity.clone(),
                selected_history: None,
                before: None,
            })
            .unwrap()
            else {
                panic!("expected recorded worker turns");
            };
            assert!(!has_more && next_before.is_none());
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
                history_identity: history_identity.clone(),
                selected_history: None,
                before: None,
            }),
            Ok(WorkResult::InvestigationTurns {
                turns,
                has_more: false,
                next_before: None
            }) if turns.is_empty()
        ));
        assert!(matches!(
            execute(WorkCommand::InvestigationTurns {
                owner: owner("amber"),
                snapshot_id,
                history_identity: Some("replaced-history".into()),
                selected_history: None,
                before: None,
            }),
            Err(error) if error.contains("history changed")
        ));
        drop(writer);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn worker_turn_continuation_pages_older_evidence_for_exact_worker() {
        let directory = scratch("continue");
        let db = directory.join("history.sqlite");
        let mut writer = Store::open_collector(&db).unwrap();
        let source = ExtensionId::parse("harness.fixture").unwrap();
        let observations: Vec<_> = (0..510)
            .map(|index| {
                let mut row = failure(
                    &source,
                    "shared",
                    Some("amber"),
                    Some(&format!("turn-{index:03}")),
                    &format!("event-{index:03}"),
                );
                row.observed_at_unix_ns = 100 + index;
                row
            })
            .collect();
        let mut cursor: Option<String> = None;
        for (index, chunk) in observations.chunks(100).enumerate() {
            let next = format!("batch-{index}");
            writer
                .commit(source.as_str(), cursor.as_deref(), &next, chunk)
                .unwrap();
            cursor = Some(next);
        }
        let snapshot_id = writer
            .query_observations(&ObservationQuery::latest(1))
            .unwrap()
            .snapshot_id;
        let history_identity = Some(writer.history_identity().unwrap());
        let owner = WorkAnchor {
            source: source.as_str().into(),
            session: "shared".into(),
            worker: Some("amber".into()),
            turn: None,
        };
        let execute = |command| {
            crate::cockpit_workflows::execute(&writer, &db, command, None, &AtomicBool::new(false))
        };
        let WorkResult::InvestigationTurns {
            turns,
            has_more,
            next_before,
        } = execute(WorkCommand::InvestigationTurns {
            owner: owner.clone(),
            snapshot_id,
            history_identity: history_identity.clone(),
            selected_history: None,
            before: None,
        })
        .unwrap()
        else {
            panic!("expected first worker turn page");
        };
        assert_eq!(turns.len(), crate::INSPECT_PAGE_SIZE);
        assert!(has_more);
        let cursor = next_before.expect("continuation cursor for older turns");
        assert_eq!(cursor.harness_id, owner.source);
        assert_eq!(cursor.snapshot_id, snapshot_id);
        let WorkResult::InvestigationTurns {
            turns: older,
            has_more: false,
            next_before: None,
        } = execute(WorkCommand::InvestigationTurns {
            owner: owner.clone(),
            snapshot_id,
            history_identity: history_identity.clone(),
            selected_history: None,
            before: Some(cursor.clone()),
        })
        .unwrap()
        else {
            panic!("expected older worker turn page");
        };
        assert_eq!(older.len(), 10);
        let ids: BTreeSet<_> = turns
            .iter()
            .chain(&older)
            .map(|turn| turn.turn_id.as_str())
            .collect();
        assert_eq!(ids.len(), 510);
        assert!(
            turns
                .iter()
                .chain(&older)
                .all(|turn| turn.worker_id.as_deref() == Some("amber"))
        );
        assert!(matches!(
            execute(WorkCommand::InvestigationTurns {
                owner: owner.clone(),
                snapshot_id,
                history_identity: history_identity.clone(),
                selected_history: None,
                before: Some(ObservationPosition {
                    harness_id: "harness.fixture.sibling".into(),
                    ..cursor
                }),
            }),
            Err(error) if error == "Invalid worker turn continuation cursor"
        ));
        drop(writer);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn legacy_worker_turn_request_rejects_replaced_selected_history() {
        for atomic in [false, true] {
            let directory = scratch(if atomic { "atomic" } else { "inplace" });
            let db = directory.join("history.sqlite");
            let replacement = directory.join("replacement.sqlite");
            let mut writer = Store::open_collector(&db).unwrap();
            let mut other = Store::open_collector(&replacement).unwrap();
            let source = ExtensionId::parse("harness.fixture").unwrap();
            writer
                .commit(
                    source.as_str(),
                    None,
                    "receipt",
                    &[failure(
                        &source,
                        "shared",
                        Some("amber"),
                        Some("reused-turn"),
                        "original-worker-failure",
                    )],
                )
                .unwrap();
            other
                .commit(
                    source.as_str(),
                    None,
                    "receipt",
                    &[failure(
                        &source,
                        "shared",
                        Some("amber"),
                        Some("replacement-turn"),
                        "replacement-worker-failure",
                    )],
                )
                .unwrap();
            let snapshot_id = writer
                .query_observations(&ObservationQuery::latest(1))
                .unwrap()
                .snapshot_id;
            let binding = crate::roster_refresh::database_stamp(&db)
                .and_then(crate::roster_refresh::DatabaseStamp::history_file_binding)
                .unwrap();
            let owner = WorkAnchor {
                source: source.as_str().into(),
                session: "shared".into(),
                worker: Some("amber".into()),
                turn: None,
            };
            let command = |selected_history| WorkCommand::InvestigationTurns {
                owner: owner.clone(),
                snapshot_id,
                history_identity: None,
                selected_history,
                before: None,
            };
            let execute = |store: &Store, selected_history| {
                crate::cockpit_workflows::execute(
                    store,
                    &db,
                    command(selected_history),
                    None,
                    &AtomicBool::new(false),
                )
            };
            assert!(matches!(
                execute(
                    &writer,
                    Some(SelectedHistory {
                        local_file: Some(binding)
                    })
                ),
                Ok(WorkResult::InvestigationTurns { turns, .. }) if turns.len() == 1
            ));
            assert!(matches!(
                execute(
                    &writer,
                    Some(SelectedHistory { local_file: None })
                ),
                Err(error) if error.contains("cannot verify the selected history")
            ));
            drop(other);
            drop(writer);
            if atomic {
                std::fs::rename(&replacement, &db).unwrap();
            } else {
                std::fs::copy(&replacement, &db).unwrap();
                let mut file = std::fs::OpenOptions::new().append(true).open(&db).unwrap();
                file.write_all(b"x").unwrap();
            }
            let reader = Store::open_read_only(&db).unwrap();
            assert!(matches!(
                execute(
                    &reader,
                    Some(SelectedHistory {
                        local_file: Some(binding)
                    })
                ),
                Err(error) if error == SELECTED_HISTORY_CHANGED
            ));
            drop(reader);
            std::fs::remove_dir_all(directory).unwrap();
        }
    }

    struct BadReader {
        identity: Option<String>,
        snapshot_id: ReadSnapshot,
        rows: Vec<Observation>,
    }

    impl ObservationStore for BadReader {
        fn source_cursor(&self, _: &str) -> Result<Option<String>, String> {
            Ok(None)
        }

        fn load_observations(&self, _: usize) -> Result<ObservationPage, String> {
            Err("unused".into())
        }

        fn query_worker_observations(
            &self,
            _: &ObservationQuery,
            _: Option<&str>,
        ) -> Result<ObservationPage, String> {
            Ok(ObservationPage {
                observations: self.rows.clone(),
                has_more: false,
                snapshot_id: self.snapshot_id,
            })
        }

        fn commit(
            &mut self,
            _: &str,
            _: Option<&str>,
            _: &str,
            _: &[Observation],
        ) -> Result<StoreCommit, String> {
            Err("unused".into())
        }
    }

    impl TurnReader for BadReader {
        fn workspace_history_identity(&self) -> Option<String> {
            self.identity.clone()
        }
    }

    struct NoWorkerReader {
        identity: Option<String>,
    }

    impl ObservationStore for NoWorkerReader {
        fn source_cursor(&self, _: &str) -> Result<Option<String>, String> {
            Ok(None)
        }

        fn load_observations(&self, _: usize) -> Result<ObservationPage, String> {
            Err("unused".into())
        }

        fn commit(
            &mut self,
            _: &str,
            _: Option<&str>,
            _: &str,
            _: &[Observation],
        ) -> Result<StoreCommit, String> {
            Err("unused".into())
        }
    }

    impl TurnReader for NoWorkerReader {
        fn workspace_history_identity(&self) -> Option<String> {
            self.identity.clone()
        }
    }

    #[test]
    fn reader_without_worker_query_fails_closed_with_limitation() {
        let source = ExtensionId::parse("harness.fixture").unwrap();
        let owner = WorkAnchor {
            source: source.as_str().into(),
            session: "shared".into(),
            worker: Some("amber".into()),
            turn: None,
        };
        let reader = NoWorkerReader {
            identity: Some("history".into()),
        };
        assert!(matches!(
            read(
                &reader,
                owner,
                11.into(),
                Some("history".into()),
                None,
                None,
                Path::new("."),
            ),
            Err(error)
                if error.contains("Could not read exact worker turns")
                    && error.contains("does not support exact worker history queries")
        ));
    }

    #[test]
    fn buggy_worker_reader_rows_cannot_escape_exact_worker_scope() {
        let source = ExtensionId::parse("harness.fixture").unwrap();
        let snapshot_id: ReadSnapshot = 11.into();
        let base = failure(
            &source,
            "shared",
            Some("amber"),
            Some("reused-turn"),
            "worker-row",
        );
        let owner = WorkAnchor {
            source: source.as_str().into(),
            session: "shared".into(),
            worker: Some("amber".into()),
            turn: None,
        };
        let good = BadReader {
            identity: Some("history".into()),
            snapshot_id,
            rows: vec![base.clone()],
        };
        assert!(matches!(
            read(
                &good,
                owner.clone(),
                snapshot_id,
                Some("history".into()),
                None,
                None,
                Path::new("."),
            ),
            Ok(WorkResult::InvestigationTurns { turns, .. }) if turns.len() == 1
        ));
        let mut wrong_worker = base.clone();
        wrong_worker.identity.worker_id = Some("sibling".into());
        let mut wrong_session = base.clone();
        wrong_session.identity.session_id = Some("other-session".into());
        let mut wrong_source = base;
        wrong_source.harness_id = ExtensionId::parse("harness.fixture.sibling").unwrap();
        for row in [wrong_worker, wrong_session, wrong_source] {
            let store = BadReader {
                identity: Some("history".into()),
                snapshot_id,
                rows: vec![row],
            };
            assert!(matches!(
                read(
                    &store,
                    owner.clone(),
                    snapshot_id,
                    Some("history".into()),
                    None,
                    None,
                    Path::new("."),
                ),
                Err(error) if error == "Turn response did not match the selected worker"
            ));
        }
    }
}
