//! Group proven recorded paths by exact scope and retain every attempt.
//!
//! This is foundation for 802 (blocked behind 801). It never consults
//! repository status or an ambient working tree. A scope is the exact
//! source/session/worker key, so the main agent and a worker editing the same
//! path stay separate and never become one session-wide diff. Facts that do
//! not record a path stay in `activity_without_paths`; no path is invented.

#![allow(dead_code)]

use super::facts::{
    EditFactInventory, FileEditFact, FileEvidenceClass, FileEvidenceKind, RenamePair,
};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct ChangeScope {
    pub source_id: Option<String>,
    pub session_id: Option<String>,
    pub worker_id: Option<String>,
}

impl ChangeScope {
    fn for_fact(fact: &FileEditFact) -> Self {
        Self {
            source_id: fact.identity.source_id().map(str::to_owned),
            session_id: fact.identity.session_id().map(str::to_owned),
            worker_id: fact.identity.worker_id().map(str::to_owned),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PathChangeGroup {
    pub path: String,
    /// Every distinct recorded attempt for this exact path and scope.
    pub attempts: Vec<FileEditFact>,
    /// Complete rename pairs explicitly recorded for this path.
    pub renames: Vec<RenamePair>,
}

impl PathChangeGroup {
    pub(crate) fn operations(&self) -> Vec<&'static str> {
        let mut operations: Vec<&'static str> = self
            .attempts
            .iter()
            .map(|attempt| attempt.action.label())
            .collect();
        operations.sort_unstable();
        operations.dedup();
        operations
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ScopeChanges {
    pub scope: ChangeScope,
    pub paths: Vec<PathChangeGroup>,
    /// Reports/attempts without recorded paths. They remain edit activity and
    /// are never expanded into a guessed (or session-wide) path group.
    pub activity_without_paths: Vec<FileEditFact>,
}

impl ScopeChanges {
    pub(crate) fn path(&self, path: &str) -> Option<&PathChangeGroup> {
        self.paths.iter().find(|group| group.path == path)
    }
}

/// Group recorded edit facts by exact scope and recorded path. Reads,
/// unclassified activity and commit/checkout facts without paths never stand
/// in for a session-wide file delta.
pub(crate) fn group_changes(inventory: &EditFactInventory) -> Vec<ScopeChanges> {
    let mut grouped: BTreeMap<ChangeScope, ScopeChanges> = BTreeMap::new();
    for fact in &inventory.facts {
        let include = matches!(
            fact.class(),
            FileEvidenceClass::Report
                | FileEvidenceClass::WriteOrCheckout
                | FileEvidenceClass::Commit
        ) || fact.is_edit_report();
        if !include || fact.class() == FileEvidenceClass::Read {
            continue;
        }
        // Workspace revisions and commit metadata never become file paths.
        if matches!(
            fact.kind,
            FileEvidenceKind::WorkspaceRevision | FileEvidenceKind::CommitArtifact
        ) {
            let scope = ChangeScope::for_fact(fact);
            grouped
                .entry(scope.clone())
                .or_insert_with(|| ScopeChanges {
                    scope,
                    ..ScopeChanges::default()
                })
                .activity_without_paths
                .push(fact.clone());
            continue;
        }
        let scope = ChangeScope::for_fact(fact);
        let entry = grouped
            .entry(scope.clone())
            .or_insert_with(|| ScopeChanges {
                scope,
                ..ScopeChanges::default()
            });
        if !fact.has_proven_paths() || fact.action.label() == "Report" {
            entry.activity_without_paths.push(fact.clone());
            continue;
        }
        let Some(recorded) = &fact.paths else {
            entry.activity_without_paths.push(fact.clone());
            continue;
        };
        let mut fact_paths: Vec<String> = Vec::new();
        for entry in &recorded.entries {
            if !fact_paths.contains(&entry.path) {
                fact_paths.push(entry.path.clone());
            }
        }
        if let Some(pair) = &fact.rename {
            for path in [&pair.from, &pair.to] {
                if !fact_paths.contains(path) {
                    fact_paths.push(path.clone());
                }
            }
        }
        if fact_paths.is_empty() {
            entry.activity_without_paths.push(fact.clone());
            continue;
        }
        for path in fact_paths {
            let group = match entry.paths.iter_mut().position(|group| group.path == path) {
                Some(index) => &mut entry.paths[index],
                None => {
                    entry.paths.push(PathChangeGroup {
                        path,
                        attempts: Vec::new(),
                        renames: Vec::new(),
                    });
                    entry.paths.last_mut().expect("just pushed")
                }
            };
            group.attempts.push(fact.clone());
            if let Some(pair) = &fact.rename
                && matches!(
                    fact.action,
                    super::facts::RecordedFileAction::Rename
                        | super::facts::RecordedFileAction::Move
                )
                && (pair.from == group.path || pair.to == group.path)
                && !group.renames.contains(pair)
            {
                group.renames.push(pair.clone());
            }
        }
    }
    let mut scopes: Vec<ScopeChanges> = grouped.into_values().collect();
    for scope in &mut scopes {
        scope
            .paths
            .sort_by(|left, right| left.path.cmp(&right.path));
        scope.activity_without_paths.sort_by(|left, right| {
            (
                left.identity.observed_at_unix_ns(),
                left.identity.source_id(),
                left.identity.session_id(),
                left.identity.worker_id(),
                left.identity.event_id(),
            )
                .cmp(&(
                    right.identity.observed_at_unix_ns(),
                    right.identity.source_id(),
                    right.identity.session_id(),
                    right.identity.worker_id(),
                    right.identity.event_id(),
                ))
        });
    }
    scopes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_evidence::changes::facts::{
        FileEvidenceKind, FileFactIdentity, LegacyFactRef, LegacyFileRecord, RecordedFileAction,
        RecordedOutcome, RecordedPath, RecordedPathRole, RecordedPaths, inventory_legacy_records,
    };

    fn legacy_fact(
        agent: Option<&str>,
        event: &str,
        at: u64,
        action: &str,
        path: &str,
    ) -> FileEditFact {
        FileEditFact {
            identity: FileFactIdentity::LegacyArchive(LegacyFactRef {
                receiver_id: "receiver-group".into(),
                source_id: Some("legacy.source".into()),
                service: Some("legacy-service".into()),
                agent_id: agent.map(str::to_owned),
                session_id: Some("session-group".into()),
                turn_id: Some("turn-group".into()),
                event_id: Some(event.into()),
                time_unix_nano: Some(at),
            }),
            kind: FileEvidenceKind::RecordedWrite,
            action: match action {
                "rename" => RecordedFileAction::Rename,
                "edit" => RecordedFileAction::Edit,
                _ => RecordedFileAction::Write,
            },
            outcome: RecordedOutcome::SucceededReported,
            counts: None,
            files: None,
            digest: None,
            artifact_revision: None,
            paths: Some(RecordedPaths {
                entries: vec![RecordedPath {
                    role: RecordedPathRole::Recorded,
                    path: path.into(),
                }],
                complete: true,
            }),
            rename: None,
            related_tool_result: None,
        }
    }

    #[test]
    fn group_same_path_edited_by_user_and_worker_stays_in_separate_scopes() {
        let inventory = inventory_legacy_records(&[
            LegacyFileRecord {
                receiver_id: "receiver-group".into(),
                source_id: Some("legacy.source".into()),
                service: Some("legacy-service".into()),
                agent_id: None,
                session_id: Some("session-group".into()),
                turn_id: Some("turn-group".into()),
                event_id: Some("user-edit".into()),
                time_unix_nano: Some(10),
                action: "edit".into(),
                result: Some("success".into()),
                paths: vec![RecordedPath {
                    role: RecordedPathRole::Recorded,
                    path: "src/shared.rs".into(),
                }],
                paths_complete: true,
                rename_from: None,
                rename_to: None,
            },
            LegacyFileRecord {
                receiver_id: "receiver-group".into(),
                source_id: Some("legacy.source".into()),
                service: Some("legacy-service".into()),
                agent_id: Some("worker-1".into()),
                session_id: Some("session-group".into()),
                turn_id: Some("turn-group".into()),
                event_id: Some("worker-edit".into()),
                time_unix_nano: Some(11),
                action: "edit".into(),
                result: Some("success".into()),
                paths: vec![RecordedPath {
                    role: RecordedPathRole::Recorded,
                    path: "src/shared.rs".into(),
                }],
                paths_complete: true,
                rename_from: None,
                rename_to: None,
            },
        ]);
        let scopes = group_changes(&inventory);
        assert_eq!(scopes.len(), 2, "user and worker scopes stay separate");
        let user = scopes
            .iter()
            .find(|scope| scope.scope.worker_id.is_none())
            .unwrap();
        let worker = scopes
            .iter()
            .find(|scope| scope.scope.worker_id.as_deref() == Some("worker-1"))
            .unwrap();
        assert_eq!(user.path("src/shared.rs").unwrap().attempts.len(), 1);
        assert_eq!(worker.path("src/shared.rs").unwrap().attempts.len(), 1);
        assert_eq!(
            user.path("src/shared.rs").unwrap().attempts[0]
                .identity
                .event_id(),
            Some("user-edit")
        );
        assert_eq!(
            worker.path("src/shared.rs").unwrap().attempts[0]
                .identity
                .event_id(),
            Some("worker-edit")
        );
        assert_ne!(user.scope, worker.scope);
    }

    #[test]
    fn group_retains_rename_pairs_and_distinct_attempts_without_inventing_paths() {
        let mut later = legacy_fact(Some("worker-1"), "edit-2", 20, "edit", "src/renamed.rs");
        later.outcome = RecordedOutcome::Reported;
        let rename = FileEditFact {
            identity: FileFactIdentity::LegacyArchive(LegacyFactRef {
                receiver_id: "receiver-group".into(),
                source_id: Some("legacy.source".into()),
                service: Some("legacy-service".into()),
                agent_id: Some("worker-1".into()),
                session_id: Some("session-group".into()),
                turn_id: Some("turn-group".into()),
                event_id: Some("rename-1".into()),
                time_unix_nano: Some(15),
            }),
            kind: FileEvidenceKind::RecordedWrite,
            action: RecordedFileAction::Rename,
            outcome: RecordedOutcome::SucceededReported,
            counts: None,
            files: None,
            digest: None,
            artifact_revision: None,
            paths: Some(RecordedPaths {
                entries: vec![
                    RecordedPath {
                        role: RecordedPathRole::From,
                        path: "src/original.rs".into(),
                    },
                    RecordedPath {
                        role: RecordedPathRole::To,
                        path: "src/renamed.rs".into(),
                    },
                ],
                complete: true,
            }),
            rename: Some(RenamePair {
                from: "src/original.rs".into(),
                to: "src/renamed.rs".into(),
            }),
            related_tool_result: None,
        };
        let first = legacy_fact(Some("worker-1"), "edit-1", 10, "edit", "src/renamed.rs");
        // A report without paths stays activity only.
        let report_without_paths = FileEditFact {
            identity: FileFactIdentity::LegacyArchive(LegacyFactRef {
                receiver_id: "receiver-group".into(),
                source_id: Some("legacy.source".into()),
                service: Some("legacy-service".into()),
                agent_id: Some("worker-1".into()),
                session_id: Some("session-group".into()),
                turn_id: Some("turn-group".into()),
                event_id: Some("report-1".into()),
                time_unix_nano: Some(25),
            }),
            kind: FileEvidenceKind::ReportedEditCounts,
            action: RecordedFileAction::Unknown,
            outcome: RecordedOutcome::Reported,
            counts: Some(super::super::facts::FileEditCounts {
                added: 1,
                ..Default::default()
            }),
            files: None,
            digest: None,
            artifact_revision: None,
            paths: None,
            rename: None,
            related_tool_result: None,
        };
        let inventory = EditFactInventory {
            facts: vec![rename, later, first, report_without_paths],
            unclassified_file_operations: Vec::new(),
        };
        let scopes = group_changes(&inventory);
        assert_eq!(scopes.len(), 1);
        let scope = &scopes[0];
        let renamed = scope.path("src/renamed.rs").unwrap();
        assert_eq!(renamed.attempts.len(), 3, "rename plus two distinct edits");
        assert_eq!(
            renamed.renames,
            vec![RenamePair {
                from: "src/original.rs".into(),
                to: "src/renamed.rs".into()
            }]
        );
        assert!(scope.path("src/original.rs").is_some());
        assert_eq!(scope.activity_without_paths.len(), 1);
        assert_eq!(
            scope.activity_without_paths[0].identity.event_id(),
            Some("report-1")
        );
    }

    #[test]
    fn concurrent_user_edit_and_colliding_source_ids_isolate_selected_run() {
        // Two sources reuse the exact same session/worker/turn IDs while a user
        // edit occurs concurrently. Scopes stay exact by source and actor.
        let mut first = legacy_fact(
            Some("shared-worker"),
            "source-a-edit",
            10,
            "edit",
            "src/shared.rs",
        );
        if let FileFactIdentity::LegacyArchive(reference) = &mut first.identity {
            reference.source_id = Some("legacy.source-a".into());
            reference.session_id = Some("shared-session".into());
            reference.turn_id = Some("shared-turn".into());
            reference.agent_id = Some("shared-worker".into());
        }
        let mut second = legacy_fact(
            Some("shared-worker"),
            "source-b-edit",
            11,
            "edit",
            "src/shared.rs",
        );
        if let FileFactIdentity::LegacyArchive(reference) = &mut second.identity {
            reference.source_id = Some("legacy.source-b".into());
            reference.session_id = Some("shared-session".into());
            reference.turn_id = Some("shared-turn".into());
            reference.agent_id = Some("shared-worker".into());
        }
        let mut user = legacy_fact(None, "user-edit", 12, "edit", "src/shared.rs");
        if let FileFactIdentity::LegacyArchive(reference) = &mut user.identity {
            reference.source_id = Some("legacy.source-b".into());
            reference.session_id = Some("shared-session".into());
            reference.turn_id = Some("shared-turn".into());
            reference.agent_id = None;
        }
        let inventory = EditFactInventory {
            facts: vec![first, second, user],
            unclassified_file_operations: Vec::new(),
        };
        let scopes = group_changes(&inventory);
        assert_eq!(scopes.len(), 3, "two sources plus concurrent user edit");
        let selected = scopes
            .iter()
            .find(|scope| {
                scope.scope.source_id.as_deref() == Some("legacy.source-b")
                    && scope.scope.worker_id.as_deref() == Some("shared-worker")
            })
            .expect("selected source/worker scope");
        let attempts = &selected.path("src/shared.rs").unwrap().attempts;
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].identity.event_id(), Some("source-b-edit"));
        assert_ne!(attempts[0].identity.event_id(), Some("source-a-edit"));
        assert_ne!(attempts[0].identity.event_id(), Some("user-edit"));
        let user_scope = scopes
            .iter()
            .find(|scope| {
                scope.scope.worker_id.is_none()
                    && scope.scope.source_id.as_deref() == Some("legacy.source-b")
            })
            .expect("user edit scope");
        assert_eq!(user_scope.path("src/shared.rs").unwrap().attempts.len(), 1);
        assert_eq!(
            user_scope.path("src/shared.rs").unwrap().attempts[0]
                .identity
                .event_id(),
            Some("user-edit")
        );
    }

    #[test]
    fn group_never_groups_reads_or_unclassified_tools_as_path_changes() {
        let mut read = legacy_fact(Some("worker-1"), "read-1", 10, "edit", "src/read.rs");
        read.kind = FileEvidenceKind::RecordedRead;
        read.action = RecordedFileAction::Read;
        let inventory = EditFactInventory {
            facts: vec![read],
            unclassified_file_operations: Vec::new(),
        };
        let scopes = group_changes(&inventory);
        assert!(scopes.is_empty());
    }
}
