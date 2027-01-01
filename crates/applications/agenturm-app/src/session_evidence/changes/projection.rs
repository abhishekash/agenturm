//! App-side Changes projection (802).
//!
//! Turns 801 typed facts into exact-scope grouped rows for the session
//! Changes view. Every path and activity row retains its exact source,
//! session and worker attribution; user/main-agent and worker rows stay
//! separate even for the same path. Rename pairs and every distinct attempt
//! are preserved. Legacy archive review projections call the same 801
//! inventory (`inventory_legacy_review_edits` / `inventory_legacy_records`)
//! instead of reclassifying actions here.

#![allow(dead_code)]

use super::facts::{
    EditFactInventory, FileEditFact, FileEvidenceClass, FileEvidenceKind, FileFactIdentity,
    LegacyFileRecord, RecordedFileAction, RenamePair, inventory_legacy_records,
    inventory_legacy_review_edits, inventory_observations,
};
use super::group::{ChangeScope, group_changes};
use super::links::{ProjectedChangeLink, project_change_links};
use agenturm_kernel::{MetricRow, Observation, ReadSnapshot};
use agenturm_ui::changes::diff::DiffView;
use agenturm_ui::changes::list::{
    ChangeList, ChangeOperation, ChangeRow, ChangeScope as UiChangeScope, LineDelta,
};
use agenturm_ui::{EvidenceRow, EvidenceSpec, EvidenceTable};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ProjectedChangeRow {
    pub id: String,
    pub scope: ChangeScope,
    pub path: Option<String>,
    pub operation: ChangeOperation,
    /// Distinct recorded actions across all attempts (sorted, deduplicated).
    pub actions: Vec<RecordedFileAction>,
    /// Every exact attempt for this path/scope or activity occurrence.
    pub attempts: Vec<FileEditFact>,
    pub rename: Option<RenamePair>,
    pub line_delta: Option<LineDelta>,
}

impl ProjectedChangeRow {
    pub(crate) fn ui_scope(&self) -> UiChangeScope {
        UiChangeScope {
            source: self.scope.source_id.clone().unwrap_or_default(),
            session: self.scope.session_id.clone().unwrap_or_default(),
            worker: self.scope.worker_id.clone(),
        }
    }

    pub(crate) fn attempt_ids(&self) -> Vec<String> {
        self.attempts.iter().map(attempt_id).collect()
    }

    pub(crate) fn to_change_row(&self) -> ChangeRow {
        ChangeRow {
            id: self.id.clone(),
            scope: self.ui_scope(),
            path: self.path.clone(),
            operation: self.operation,
            line_delta: self.line_delta,
            attempts: self.attempt_ids(),
            rename: self
                .rename
                .as_ref()
                .map(|pair| (pair.from.clone(), pair.to.clone())),
        }
    }

    /// Exact observation attempt that can be selected for authorized edit
    /// detail. Legacy archive rows keep no native grant selection and return
    /// `None`; the diff surface resolves that to a safe Missing fallback.
    pub(crate) fn native_edit_attempt(&self, selected_path: Option<&str>) -> Option<&FileEditFact> {
        let mut candidates: Vec<&FileEditFact> = self
            .attempts
            .iter()
            .filter(|fact| {
                matches!(fact.identity, FileFactIdentity::Observation(_))
                    && matches!(
                        fact.kind,
                        FileEvidenceKind::ReportedEditCounts
                            | FileEvidenceKind::ReportedTargets
                            | FileEvidenceKind::RecordedWrite
                    )
                    && (fact.is_edit_report() || fact.class() == FileEvidenceClass::Report)
            })
            .filter(|fact| match (selected_path, &fact.paths) {
                (Some(selected), Some(paths)) => paths.paths().any(|path| path == selected),
                (Some(_), None) => self.path.is_none(),
                (None, _) => true,
            })
            .collect();
        candidates.sort_by(|left, right| attempt_order(left).cmp(&attempt_order(right)));
        candidates.pop()
    }
}

fn attempt_order(fact: &FileEditFact) -> (Option<u64>, Option<&str>, Option<u32>) {
    (
        fact.identity.observed_at_unix_ns(),
        fact.identity.event_id(),
        fact.identity.revision(),
    )
}

fn attempt_id(fact: &FileEditFact) -> String {
    match &fact.identity {
        FileFactIdentity::Observation(fact) => {
            format!("{}:{}", fact.event_id, fact.revision)
        }
        FileFactIdentity::LegacyArchive(fact) => format!(
            "{}:{}:{}",
            fact.receiver_id,
            fact.event_id.as_deref().unwrap_or("event"),
            fact.time_unix_nano.unwrap_or(0)
        ),
    }
}

fn row_scope_key(scope: &ChangeScope) -> String {
    format!(
        "{}:{}:{}",
        scope.source_id.as_deref().unwrap_or("unknown-source"),
        scope.session_id.as_deref().unwrap_or("unknown-session"),
        scope.worker_id.as_deref().unwrap_or("main")
    )
}

fn row_id(scope: &ChangeScope, kind: &str, target: &str) -> String {
    format!("{}:{kind}:{target}", row_scope_key(scope))
}

fn operation_for_action(action: RecordedFileAction) -> Option<ChangeOperation> {
    Some(match action {
        RecordedFileAction::Report => ChangeOperation::ReportedEdit,
        RecordedFileAction::Read => ChangeOperation::Read,
        RecordedFileAction::Write => ChangeOperation::Write,
        RecordedFileAction::Edit => ChangeOperation::Edit,
        RecordedFileAction::Create => ChangeOperation::Create,
        RecordedFileAction::Delete => ChangeOperation::Delete,
        RecordedFileAction::Patch => ChangeOperation::Patch,
        RecordedFileAction::Rename => ChangeOperation::Rename,
        RecordedFileAction::Move => ChangeOperation::Move,
        RecordedFileAction::Checkout => ChangeOperation::Checkout,
        RecordedFileAction::Commit => ChangeOperation::Commit,
        RecordedFileAction::WorkspaceRevision => ChangeOperation::WorkspaceRevision,
        RecordedFileAction::Unknown => return None,
    })
}

fn operation_for_fact(fact: &FileEditFact) -> ChangeOperation {
    match fact.kind {
        FileEvidenceKind::ReportedTargets => ChangeOperation::ReportedChange,
        FileEvidenceKind::ReportedEditCounts => {
            operation_for_action(fact.action).unwrap_or(ChangeOperation::ReportedEdit)
        }
        FileEvidenceKind::RecordedRead => ChangeOperation::Read,
        FileEvidenceKind::RecordedReport => ChangeOperation::ReportedEdit,
        FileEvidenceKind::RecordedWrite
        | FileEvidenceKind::RecordedCheckout
        | FileEvidenceKind::RecordedCommit
        | FileEvidenceKind::WorkspaceRevision
        | FileEvidenceKind::CommitArtifact => {
            operation_for_action(fact.action).unwrap_or(ChangeOperation::Unknown)
        }
        FileEvidenceKind::GenericFileOperation | FileEvidenceKind::UnclassifiedFileAction => {
            ChangeOperation::Unknown
        }
    }
}

fn operation_for_attempts(attempts: &[FileEditFact]) -> ChangeOperation {
    let mut operations: Vec<ChangeOperation> = attempts
        .iter()
        .map(operation_for_fact)
        .filter(|operation| *operation != ChangeOperation::Unknown)
        .collect();
    operations.sort_by_key(|operation| operation.label());
    operations.dedup();
    match operations.as_slice() {
        [] => ChangeOperation::Unknown,
        [single] => *single,
        _ => ChangeOperation::Multiple,
    }
}

fn distinct_actions(attempts: &[FileEditFact]) -> Vec<RecordedFileAction> {
    let mut actions: Vec<RecordedFileAction> = attempts.iter().map(|fact| fact.action).collect();
    actions.sort();
    actions.dedup();
    actions
}

fn sorted_attempts(mut attempts: Vec<FileEditFact>) -> Vec<FileEditFact> {
    attempts.sort_by(|left, right| {
        (
            left.identity.observed_at_unix_ns(),
            left.identity.event_id(),
            left.identity.revision(),
        )
            .cmp(&(
                right.identity.observed_at_unix_ns(),
                right.identity.event_id(),
                right.identity.revision(),
            ))
    });
    attempts
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ChangeProjection {
    pub rows: Vec<ProjectedChangeRow>,
    links: BTreeMap<String, ProjectedChangeLink>,
}

/// A filtered Changes list plus aligned presentation data. `visible_indices`
/// and `visible_ids` are in display order, 1:1 with `table.rows`; selection
/// follows the stable `ChangeRow.id`, not a raw index.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ChangeListPresentation {
    pub list: ChangeList,
    pub pane_rows: Vec<MetricRow>,
    pub table: EvidenceTable,
    /// Actual indices into `ChangeProjection.rows` in display order, aligned
    /// 1:1 with `table.rows`.
    pub visible_indices: Vec<usize>,
    /// Stable row IDs in display order, aligned 1:1 with `table.rows`.
    pub visible_ids: Vec<String>,
    /// Exact return position for each visible row (or `None` when the row has
    /// no exact native linkage), aligned 1:1 with `table.rows`.
    pub return_positions: Vec<Option<agenturm_ui::changes::links::ReturnPosition>>,
}

impl ChangeProjection {
    pub(crate) fn from_inventory(inventory: &EditFactInventory) -> Self {
        let scopes = group_changes(inventory);
        let mut rows = Vec::new();
        for scope_changes in scopes {
            let scope = scope_changes.scope;
            for group in &scope_changes.paths {
                let attempts = sorted_attempts(group.attempts.clone());
                let operation = operation_for_attempts(&attempts);
                rows.push(ProjectedChangeRow {
                    id: row_id(&scope, "path", &group.path),
                    scope: scope.clone(),
                    path: Some(group.path.clone()),
                    operation,
                    actions: distinct_actions(&attempts),
                    attempts,
                    rename: group.renames.first().cloned(),
                    line_delta: None,
                });
            }
            for (index, fact) in scope_changes.activity_without_paths.iter().enumerate() {
                let id_target = format!(
                    "{index}:{}:{}",
                    fact.identity.event_id().unwrap_or("event"),
                    fact.identity.revision().unwrap_or(0)
                );
                rows.push(ProjectedChangeRow {
                    id: row_id(&scope, "activity", &id_target),
                    scope: scope.clone(),
                    path: None,
                    operation: operation_for_fact(fact),
                    actions: vec![fact.action],
                    attempts: vec![fact.clone()],
                    rename: fact.rename.clone(),
                    line_delta: None,
                });
            }
        }
        Self {
            rows,
            links: BTreeMap::new(),
        }
    }

    pub(crate) fn from_observations(
        evidence: &[&Observation],
        snapshot_id: Option<ReadSnapshot>,
    ) -> Self {
        let mut projection = Self::from_inventory(&inventory_observations(evidence, snapshot_id));
        projection.attach_links(evidence);
        projection
    }

    pub(crate) fn from_legacy_review(review: &Value) -> Self {
        Self::from_inventory(&inventory_legacy_review_edits(review))
    }

    pub(crate) fn from_legacy_records(records: &[LegacyFileRecord]) -> Self {
        Self::from_inventory(&inventory_legacy_records(records))
    }

    pub(crate) fn change_list(&self) -> ChangeList {
        ChangeList::new(
            self.rows
                .iter()
                .map(ProjectedChangeRow::to_change_row)
                .collect(),
        )
    }

    pub(crate) fn row(&self, id: &str) -> Option<&ProjectedChangeRow> {
        self.rows.iter().find(|row| row.id == id)
    }

    pub(crate) fn row_mut(&mut self, id: &str) -> Option<&mut ProjectedChangeRow> {
        self.rows.iter_mut().find(|row| row.id == id)
    }

    /// Attach exact request/check linkage for native observation rows.
    pub(crate) fn attach_links(&mut self, evidence: &[&Observation]) {
        self.links = project_change_links(&self.rows, evidence);
    }

    pub(crate) fn with_links(mut self, evidence: &[&Observation]) -> Self {
        self.attach_links(evidence);
        self
    }

    pub(crate) fn link_for_row(&self, row_id: &str) -> Option<&ProjectedChangeLink> {
        self.links.get(row_id)
    }

    /// Exact return position for navigating back to the originating request
    /// (or the selected change when no request was recorded).
    pub(crate) fn return_position_for_row(
        &self,
        row_id: &str,
    ) -> Option<&agenturm_ui::changes::links::ReturnPosition> {
        self.link_for_row(row_id)
            .map(ProjectedChangeLink::return_position)
    }

    /// Exact return positions aligned 1:1 with `rows` in unfiltered order.
    pub(crate) fn return_positions(
        &self,
    ) -> Vec<Option<agenturm_ui::changes::links::ReturnPosition>> {
        self.rows
            .iter()
            .map(|row| self.return_position_for_row(&row.id).cloned())
            .collect()
    }

    pub(crate) fn rows_for_path(&self, path: &str) -> Vec<&ProjectedChangeRow> {
        self.rows
            .iter()
            .filter(|row| row.path.as_deref() == Some(path))
            .collect()
    }

    /// Apply a line delta only when derived from a proven authorized diff.
    /// Missing/unproven diff evidence never writes a zero delta.
    pub(crate) fn apply_proven_diff(&mut self, row_id: &str, diff: &DiffView) -> Option<LineDelta> {
        let delta = diff.proven_line_delta()?;
        let row = self.row_mut(row_id)?;
        row.line_delta = Some(delta);
        Some(delta)
    }

    /// App pane rows plus the Changes evidence table. Rows keep exact scope
    /// attribution; ordinary details use safe role labels while exact
    /// source/session/worker/attempt/link references stay in the `#`
    /// references. Unfiltered presentation preserves accepted 802 behavior.
    pub(crate) fn presentation(&self) -> (Vec<MetricRow>, EvidenceTable) {
        let list = self.change_list();
        let presented = self.presentation_for_list(&list);
        (presented.pane_rows, presented.table)
    }

    /// Filtered Changes presentation for the UI list. Filter matches recorded
    /// path/activity/operation/worker only; visible rows keep stable row IDs,
    /// parent-disambiguated labels, a proven delta only when present, and no
    /// invented totals or blank statistic cells.
    pub(crate) fn filtered_presentation(&self, filter: &str) -> ChangeListPresentation {
        let mut list = self.change_list();
        if !filter.trim().is_empty() {
            list.set_filter(filter);
        }
        self.presentation_for_list(&list)
    }

    /// Present an existing `ChangeList` (preserving its applied filter and
    /// exact selected row identity) with aligned table rows and references.
    pub(crate) fn presentation_for_list(&self, list: &ChangeList) -> ChangeListPresentation {
        let labels = list.display_labels();
        let mut pane_rows = Vec::new();
        let mut table_rows = Vec::new();
        let mut references = Vec::new();
        let mut visible_indices = Vec::new();
        let mut visible_ids = Vec::new();
        let mut return_positions = Vec::new();
        for index in list.visible() {
            let Some(row) = self.rows.get(index) else {
                continue;
            };
            if list.rows().get(index).map(|row| row.id.as_str()) != Some(row.id.as_str()) {
                continue;
            }
            visible_indices.push(index);
            visible_ids.push(row.id.clone());
            return_positions.push(self.return_position_for_row(&row.id).cloned());
            let ui_row = row.to_change_row();
            let label = labels
                .get(&row.id)
                .cloned()
                .unwrap_or_else(|| ui_row.path_label());
            let cells = ui_row.cells_with_label(&label);
            let mut details: Vec<MetricRow> = ui_row
                .detail_rows()
                .into_iter()
                .map(|(label, value)| MetricRow {
                    label: label.to_owned(),
                    value,
                })
                .collect();
            if let Some(link) = self.link_for_row(&row.id) {
                details.extend(link.detail_rows());
            }
            table_rows.push(EvidenceRow { cells, details });
            let mut row_references: Vec<MetricRow> = ui_row
                .reference_rows()
                .into_iter()
                .map(|(label, value)| MetricRow {
                    label: label.to_owned(),
                    value,
                })
                .collect();
            for fact in &row.attempts {
                row_references.push(MetricRow {
                    label: "Evidence".to_owned(),
                    value: format!(
                        "{} · {} · {} · {}",
                        fact.class().label(),
                        fact.action.label(),
                        fact.outcome.label(),
                        attempt_id(fact)
                    ),
                });
            }
            if let Some(link) = self.link_for_row(&row.id) {
                row_references.extend(link.reference_rows());
            }
            references.push(row_references);
            let role = if row
                .scope
                .worker_id
                .as_deref()
                .is_some_and(|worker| !worker.is_empty())
            {
                "worker"
            } else {
                "main agent"
            };
            pane_rows.push(MetricRow {
                label: row.operation.label().to_owned(),
                value: format!("{label} · {role}"),
            });
        }
        if self.rows.is_empty() {
            pane_rows.push(MetricRow {
                label: "Changes".to_owned(),
                value: "No recorded file change evidence for this session".to_owned(),
            });
        } else if visible_ids.is_empty() {
            pane_rows.push(MetricRow {
                label: "Changes".to_owned(),
                value: "No recorded file changes match this filter".to_owned(),
            });
        }
        let spec = EvidenceSpec {
            title: "Changes",
            inspector: "Change detail",
            columns: &[("Path", 5), ("Operation", 3), ("Lines", 2)],
            empty: "No recorded file change evidence for this session.",
        };
        let mut table = spec.table(table_rows);
        table.references = references;
        ChangeListPresentation {
            list: list.clone(),
            pane_rows,
            table,
            visible_indices,
            visible_ids,
            return_positions,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_evidence::changes::facts::{
        FileEvidenceKind, FileFactIdentity, LegacyFactRef, RecordedOutcome, RecordedPath,
        RecordedPathRole, RecordedPaths,
    };
    use agenturm_kernel::{
        ExtensionId, FileChange, FileEdit, ObservationIdentity, ObservationKind, ObservationScope,
    };
    use agenturm_ui::changes::diff::{DiffFallback, DiffView as UiDiffView};
    use agenturm_ui::changes::list::ChangeOperation;
    use serde_json::json;

    const SOURCE: &str = "harness.synthetic-802";
    const SESSION: &str = "session-802";
    const TURN: &str = "turn-802";

    fn observation(
        event: &str,
        worker: Option<&str>,
        operation: &str,
        at: u64,
        kind: ObservationKind,
    ) -> Observation {
        let mut identity = ObservationIdentity::session(SESSION);
        identity.scope = ObservationScope::Session;
        identity.worker_id = worker.map(str::to_owned);
        identity.turn_id = Some(TURN.into());
        identity.operation_id = Some(operation.into());
        Observation {
            harness_id: ExtensionId::parse(SOURCE).unwrap(),
            event_id: event.into(),
            revision: 0,
            identity,
            observed_at_unix_ns: at,
            kind,
        }
    }

    fn fact_with_path(
        agent: Option<&str>,
        event: &str,
        at: u64,
        action: RecordedFileAction,
        path: &str,
    ) -> FileEditFact {
        FileEditFact {
            identity: FileFactIdentity::LegacyArchive(LegacyFactRef {
                receiver_id: "receiver-802".into(),
                source_id: Some("legacy.source".into()),
                service: Some("legacy-service".into()),
                agent_id: agent.map(str::to_owned),
                session_id: Some(SESSION.into()),
                turn_id: Some(TURN.into()),
                event_id: Some(event.into()),
                time_unix_nano: Some(at),
            }),
            kind: FileEvidenceKind::RecordedWrite,
            action,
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
    fn group_projection_same_path_user_and_worker_never_merge_into_one_row_or_diff() {
        let inventory = EditFactInventory {
            facts: vec![
                fact_with_path(
                    None,
                    "user-edit",
                    10,
                    RecordedFileAction::Edit,
                    "src/shared.rs",
                ),
                fact_with_path(
                    Some("worker-a"),
                    "worker-edit",
                    11,
                    RecordedFileAction::Edit,
                    "src/shared.rs",
                ),
            ],
            unclassified_file_operations: Vec::new(),
        };
        let projection = ChangeProjection::from_inventory(&inventory);
        let shared = projection.rows_for_path("src/shared.rs");
        assert_eq!(
            shared.len(),
            2,
            "user and worker keep separate exact scopes"
        );
        assert_ne!(shared[0].id, shared[1].id);
        assert_ne!(shared[0].scope.worker_id, shared[1].scope.worker_id);
        assert!(shared.iter().all(|row| row.attempts.len() == 1));
        assert_eq!(shared[0].scope.worker_id, None);
        assert_eq!(shared[1].scope.worker_id.as_deref(), Some("worker-a"));
        // Presentation carries both rows, never an aggregate session total.
        let (pane_rows, table) = projection.presentation();
        assert_eq!(table.rows.len(), 2);
        assert!(pane_rows.iter().any(|row| row.value.contains("main agent")));
        assert!(pane_rows.iter().any(|row| row.value.contains("worker")));
        let refs_worker = table
            .references
            .iter()
            .flatten()
            .any(|row| row.label == "Worker" && row.value == "worker-a");
        assert!(refs_worker, "exact worker attribution stays in references");
        assert!(
            table
                .rows
                .iter()
                .all(|row| !row.cells[0].contains("worker-a"))
        );
    }

    #[test]
    fn group_projection_retains_rename_pairs_and_distinct_attempts() {
        let mut rename = FileEditFact {
            identity: FileFactIdentity::LegacyArchive(LegacyFactRef {
                receiver_id: "receiver-802".into(),
                source_id: Some("legacy.source".into()),
                service: Some("legacy-service".into()),
                agent_id: Some("worker-r".into()),
                session_id: Some(SESSION.into()),
                turn_id: Some(TURN.into()),
                event_id: Some("rename-1".into()),
                time_unix_nano: Some(10),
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
                        path: "src/old.rs".into(),
                    },
                    RecordedPath {
                        role: RecordedPathRole::To,
                        path: "src/new.rs".into(),
                    },
                ],
                complete: true,
            }),
            rename: Some(RenamePair {
                from: "src/old.rs".into(),
                to: "src/new.rs".into(),
            }),
            related_tool_result: None,
        };
        let edit_one = fact_with_path(
            Some("worker-r"),
            "edit-1",
            20,
            RecordedFileAction::Edit,
            "src/new.rs",
        );
        let mut edit_two = fact_with_path(
            Some("worker-r"),
            "edit-2",
            30,
            RecordedFileAction::Edit,
            "src/new.rs",
        );
        edit_two.outcome = RecordedOutcome::Reported;
        rename.outcome = RecordedOutcome::Reported;
        let inventory = EditFactInventory {
            facts: vec![rename, edit_one, edit_two],
            unclassified_file_operations: Vec::new(),
        };
        let projection = ChangeProjection::from_inventory(&inventory);
        let new_path = projection
            .rows_for_path("src/new.rs")
            .into_iter()
            .next()
            .expect("renamed path row");
        assert_eq!(new_path.attempts.len(), 3, "all distinct attempts retained");
        assert_eq!(
            new_path.rename,
            Some(RenamePair {
                from: "src/old.rs".into(),
                to: "src/new.rs".into()
            })
        );
        assert_eq!(new_path.operation, ChangeOperation::Multiple);
        assert!(new_path.actions.contains(&RecordedFileAction::Rename));
        assert!(new_path.actions.contains(&RecordedFileAction::Edit));
        let rename_row = projection
            .rows_for_path("src/old.rs")
            .into_iter()
            .next()
            .expect("source path row retained");
        assert_eq!(rename_row.rename, new_path.rename);
        let change_list = projection.change_list();
        let table_row = change_list
            .rows()
            .iter()
            .find(|row| row.path.as_deref() == Some("src/new.rs"))
            .unwrap();
        assert_eq!(table_row.attempts.len(), 3);
        assert!(table_row.rename.is_some());
    }

    #[test]
    fn group_legacy_review_projection_uses_801_inventory_and_keeps_exact_worker_scope() {
        let review = json!({
            "format": "agenturm-review-v1",
            "edits": [
                {
                    "source": {
                        "receiver_id": "receiver-802", "id": "edit-user", "session_id": SESSION,
                        "agent_id": null, "time_unix_nano": 10
                    },
                    "path": "src/lib.rs", "action": "edit",
                    "paths": [{"path": "src/lib.rs", "role": "recorded"}],
                    "paths_complete": true, "from_path": null, "to_path": null,
                    "result": "success", "effect": "recorded success"
                },
                {
                    "source": {
                        "receiver_id": "receiver-802", "id": "edit-worker", "session_id": SESSION,
                        "agent_id": "worker-9", "time_unix_nano": 11
                    },
                    "path": "src/lib.rs", "action": "edit",
                    "paths": [{"path": "src/lib.rs", "role": "recorded"}],
                    "paths_complete": true, "from_path": null, "to_path": null,
                    "result": "success", "effect": "recorded success"
                },
                {
                    "source": {
                        "receiver_id": "receiver-802", "id": "edit-worker-2", "session_id": SESSION,
                        "agent_id": "worker-9", "time_unix_nano": 12
                    },
                    "path": "src/lib.rs", "action": "edit",
                    "paths": [{"path": "src/lib.rs", "role": "recorded"}],
                    "paths_complete": true, "from_path": null, "to_path": null,
                    "result": "success", "effect": "recorded success"
                }
            ]
        });
        let projection = ChangeProjection::from_legacy_review(&review);
        let rows = projection.rows_for_path("src/lib.rs");
        assert_eq!(
            rows.len(),
            2,
            "legacy rows are grouped by exact worker scope"
        );
        let main = rows
            .iter()
            .find(|row| row.scope.worker_id.is_none())
            .unwrap();
        let worker = rows
            .iter()
            .find(|row| row.scope.worker_id.as_deref() == Some("worker-9"))
            .unwrap();
        assert_eq!(main.attempts.len(), 1);
        assert_eq!(
            worker.attempts.len(),
            2,
            "distinct worker attempts retained"
        );
        assert_eq!(main.path.as_deref(), Some("src/lib.rs"));
        assert_eq!(main.operation, ChangeOperation::Edit);
        // Consumer goes through the 801 inventory exactly (identity preserved).
        assert!(projection.rows.iter().all(|row| {
            row.attempts
                .iter()
                .all(|fact| matches!(fact.identity, FileFactIdentity::LegacyArchive(_)))
        }));
    }

    #[test]
    fn group_observation_projection_keeps_unknown_paths_as_edit_activity_and_preserves_attempts() {
        let rows = [
            observation(
                "edit-1",
                Some("worker-1"),
                "op-create",
                10,
                ObservationKind::FileEdit(FileEdit {
                    added: 1,
                    ..FileEdit::default()
                }),
            ),
            observation(
                "edit-2",
                Some("worker-1"),
                "op-edit",
                20,
                ObservationKind::FileEdit(FileEdit {
                    updated: 1,
                    ..FileEdit::default()
                }),
            ),
            observation(
                "change-1",
                None,
                "op-change",
                30,
                ObservationKind::FileChange(FileChange {
                    files: 2,
                    digest: "a".repeat(64),
                }),
            ),
        ];
        let refs: Vec<&Observation> = rows.iter().collect();
        let projection = ChangeProjection::from_observations(&refs, Some(ReadSnapshot::from(1)));
        assert_eq!(projection.rows.len(), 3);
        assert!(projection.rows.iter().all(|row| row.path.is_none()));
        let worker_rows: Vec<_> = projection
            .rows
            .iter()
            .filter(|row| row.scope.worker_id.as_deref() == Some("worker-1"))
            .collect();
        assert_eq!(
            worker_rows.len(),
            2,
            "distinct edit attempts stay separate when paths unknown"
        );
        assert!(worker_rows.iter().all(|row| row.attempts.len() == 1));
        assert!(worker_rows.iter().all(|row| row.path.is_none()));
        let target_row = &worker_rows[1];
        assert_eq!(target_row.operation, ChangeOperation::Edit);
        let attempt = target_row
            .native_edit_attempt(None)
            .expect("native edit target");
        let FileFactIdentity::Observation(fact) = &attempt.identity else {
            panic!("observation identity expected");
        };
        assert_eq!(fact.operation_id.as_deref(), Some("op-edit"));
        assert_eq!(fact.event_id, "edit-2");
        let ui_row = target_row.to_change_row();
        assert_eq!(ui_row.path_label(), "Edit activity · path not captured");
        assert!(ui_row.cells().iter().all(|cell| !cell.is_empty()));
    }

    #[test]
    fn group_projection_presentation_shows_parent_disambiguation_and_proven_delta_only() {
        let inventory = EditFactInventory {
            facts: vec![
                fact_with_path(None, "a", 10, RecordedFileAction::Edit, "src/lib.rs"),
                fact_with_path(
                    Some("worker-1"),
                    "b",
                    11,
                    RecordedFileAction::Edit,
                    "tests/lib.rs",
                ),
            ],
            unclassified_file_operations: Vec::new(),
        };
        let mut projection = ChangeProjection::from_inventory(&inventory);
        let first_id = projection.rows[0].id.clone();
        let diff = UiDiffView::from_authorized_text(
            "Recorded edit · event a · revision 0",
            Some("src/lib.rs"),
            "Updated src/lib.rs\n@@ -1 +1 @@\n-old\n+new\n",
        );
        assert_eq!(
            projection.apply_proven_diff(&first_id, &diff),
            Some(LineDelta {
                added: 1,
                removed: 1
            })
        );
        let fallback = UiDiffView::fallback(
            "Recorded edit · event b · revision 0",
            Some("tests/lib.rs".into()),
            DiffFallback::Missing,
        );
        let second_id = projection.rows[1].id.clone();
        assert_eq!(projection.apply_proven_diff(&second_id, &fallback), None);
        assert_eq!(
            projection.rows[1].line_delta, None,
            "no zero delta invented"
        );
        let (pane_rows, table) = projection.presentation();
        assert_eq!(table.rows[0].cells, vec!["src/lib.rs", "Edit", "+1 -1"]);
        assert_eq!(table.rows[1].cells, vec!["tests/lib.rs", "Edit"]);
        assert!(table.rows[0].cells[0].contains("src/lib.rs"));
        assert!(table.rows[1].cells[0].contains("tests/lib.rs"));
        assert!(pane_rows.iter().all(|row| !row.label.is_empty()));
        let details = &table.rows[0].details;
        assert!(
            details
                .iter()
                .any(|row| row.label == "Line delta" && row.value == "+1 -1")
        );
        assert!(
            table.rows[1]
                .details
                .iter()
                .all(|row| row.label != "Line delta")
        );
    }

    #[test]
    fn projection_filtered_presentation_keeps_stable_ids_parent_labels_and_proven_delta_only() {
        let inventory = EditFactInventory {
            facts: vec![
                fact_with_path(
                    None,
                    "a",
                    10,
                    RecordedFileAction::Edit,
                    "crates/a/src/lib.rs",
                ),
                fact_with_path(
                    Some("worker-b"),
                    "b",
                    11,
                    RecordedFileAction::Edit,
                    "crates/b/src/lib.rs",
                ),
            ],
            unclassified_file_operations: Vec::new(),
        };
        let mut projection = ChangeProjection::from_inventory(&inventory);
        let a_id = projection
            .rows
            .iter()
            .find(|row| row.path.as_deref() == Some("crates/a/src/lib.rs"))
            .unwrap()
            .id
            .clone();
        let b_id = projection
            .rows
            .iter()
            .find(|row| row.path.as_deref() == Some("crates/b/src/lib.rs"))
            .unwrap()
            .id
            .clone();

        let all = projection.filtered_presentation("");
        assert_eq!(all.visible_ids, vec![a_id.clone(), b_id.clone()]);
        assert_eq!(all.visible_indices, vec![0, 1]);
        assert_eq!(all.return_positions, vec![None, None]);
        assert_eq!(all.table.rows.len(), 2);
        assert_eq!(all.table.rows[0].cells, vec!["crates/a/src/lib.rs", "Edit"]);
        assert_eq!(all.table.rows[1].cells, vec!["crates/b/src/lib.rs", "Edit"]);
        assert!(
            all.table
                .rows
                .iter()
                .all(|row| row.cells.iter().all(|cell| !cell.trim().is_empty()))
        );
        assert!(all.table.rows.iter().all(|row| {
            row.details
                .iter()
                .all(|detail| detail.label != "Line delta")
        }));
        assert!(
            all.table
                .rows
                .iter()
                .flat_map(|row| row.cells.iter())
                .all(|cell| !cell.contains("+0") && !cell.contains("-0"))
        );
        assert!(all.pane_rows.iter().all(|row| !row.value.contains("total")));

        let filtered = projection.filtered_presentation("crates/b");
        assert_eq!(filtered.visible_ids, vec![b_id.clone()]);
        assert_eq!(filtered.visible_indices, vec![1]);
        assert_eq!(filtered.list.selected_id(), Some(b_id.as_str()));
        assert_eq!(filtered.list.selected_position(), Some(0));
        assert_eq!(filtered.list.filtered_entries().len(), 1);
        assert_eq!(filtered.list.filtered_entries()[0].id, b_id);
        assert_eq!(
            filtered.table.rows[0].cells,
            vec!["crates/b/src/lib.rs", "Edit"]
        );

        // Only a proven authorized diff writes a line delta for that row.
        let diff = UiDiffView::from_authorized_text(
            "Recorded edit · event a · revision 0",
            Some("crates/a/src/lib.rs"),
            "Updated crates/a/src/lib.rs\n@@ -1 +1 @@\n-old\n+new\n",
        );
        assert_eq!(
            projection.apply_proven_diff(&a_id, &diff),
            Some(LineDelta {
                added: 1,
                removed: 1
            })
        );
        let proven = projection.filtered_presentation("");
        let a_index = proven
            .visible_ids
            .iter()
            .position(|id| id == &a_id)
            .unwrap();
        let b_index = proven
            .visible_ids
            .iter()
            .position(|id| id == &b_id)
            .unwrap();
        assert_eq!(
            proven.table.rows[a_index].cells,
            vec!["crates/a/src/lib.rs", "Edit", "+1 -1"]
        );
        assert_eq!(
            proven.table.rows[b_index].cells,
            vec!["crates/b/src/lib.rs", "Edit"]
        );
        assert!(
            proven.table.rows[b_index]
                .details
                .iter()
                .all(|detail| detail.label != "Line delta")
        );
        assert_eq!(proven.list.rows()[b_index].line_delta, None);

        // An existing ChangeList keeps its applied filter/selection identity
        // when presentation is rebuilt for it.
        let mut list = projection.change_list();
        list.set_filter("crates/a");
        assert_eq!(list.selected_id(), Some(a_id.as_str()));
        let presented = projection.presentation_for_list(&list);
        assert_eq!(presented.visible_ids, vec![a_id]);
        assert_eq!(presented.table.rows.len(), 1);
        assert_eq!(presented.table.rows[0].cells[2], "+1 -1");

        let none = projection.filtered_presentation("missing-file");
        assert!(none.visible_ids.is_empty());
        assert!(none.table.rows.is_empty());
        assert!(
            none.pane_rows
                .iter()
                .any(|row| row.value.contains("match this filter"))
        );
    }

    #[test]
    fn projection_filtered_unknown_path_reports_edit_activity_only() {
        let rows = [observation(
            "edit-1",
            Some("worker-1"),
            "op-edit",
            10,
            ObservationKind::FileEdit(agenturm_kernel::FileEdit {
                updated: 1,
                ..Default::default()
            }),
        )];
        let refs: Vec<&Observation> = rows.iter().collect();
        let projection = ChangeProjection::from_observations(&refs, Some(ReadSnapshot::from(1)));
        let filtered = projection.filtered_presentation("edit activity");
        assert_eq!(filtered.visible_ids.len(), 1);
        assert_eq!(filtered.visible_ids[0], projection.rows[0].id);
        assert_eq!(
            filtered.table.rows[0].cells,
            vec!["Edit activity · path not captured", "Edit"]
        );
        assert!(
            filtered.table.rows[0]
                .details
                .iter()
                .any(|detail| detail.label == "Path"
                    && detail.value == "Edit activity · path not captured")
        );
        assert!(
            filtered.table.rows[0]
                .details
                .iter()
                .all(|detail| detail.label != "Line delta")
        );
        assert!(
            filtered.table.rows[0]
                .cells
                .iter()
                .all(|cell| !cell.trim().is_empty())
        );
        assert_eq!(filtered.list.rows()[0].line_delta, None);
    }
}
