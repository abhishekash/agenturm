//! File list projection for the Changes surface (foundation for 803).
//!
//! Rows show only recorded path/operation and proven line deltas. Unknown
//! paths stay explicit edit activity. The list holds no aggregate totals and
//! never renders blank or invented statistics.

#![allow(dead_code)]

use std::collections::BTreeMap;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ChangeScope {
    pub source: String,
    pub session: String,
    pub worker: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChangeOperation {
    ReportedEdit,
    ReportedChange,
    Read,
    Write,
    Edit,
    Create,
    Delete,
    Patch,
    Rename,
    Move,
    Checkout,
    Commit,
    WorkspaceRevision,
    Multiple,
    Unknown,
}

impl ChangeOperation {
    pub fn label(self) -> &'static str {
        match self {
            Self::ReportedEdit => "Reported edit",
            Self::ReportedChange => "Reported change",
            Self::Read => "Read",
            Self::Write => "Write",
            Self::Edit => "Edit",
            Self::Create => "Create",
            Self::Delete => "Delete",
            Self::Patch => "Patch",
            Self::Rename => "Rename",
            Self::Move => "Move",
            Self::Checkout => "Checkout",
            Self::Commit => "Commit",
            Self::WorkspaceRevision => "Workspace revision",
            Self::Multiple => "Multiple recorded operations",
            Self::Unknown => "Action not captured",
        }
    }
}

/// Proven line delta from a recorded diff only. Missing diff evidence stays
/// `None`; it is never rendered as zero.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LineDelta {
    pub added: u32,
    pub removed: u32,
}

impl LineDelta {
    pub fn label(self) -> String {
        format!("+{} -{}", self.added, self.removed)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChangeRow {
    /// Exact fact/operation identity supplied by the host. Identity is used
    /// for selection and return navigation; it is never synthesized here.
    pub id: String,
    pub scope: ChangeScope,
    /// Proven path from legacy archive or granted detail; `None` when the
    /// recorded evidence did not include a path.
    pub path: Option<String>,
    pub operation: ChangeOperation,
    pub line_delta: Option<LineDelta>,
    /// Distinct attempt identities retained for this path/scope.
    pub attempts: Vec<String>,
    pub rename: Option<(String, String)>,
}

impl ChangeRow {
    pub fn is_unknown_path(&self) -> bool {
        self.path
            .as_deref()
            .is_none_or(|path| path.trim().is_empty())
    }

    /// Unknown paths report edit activity only.
    pub fn activity_only(&self) -> bool {
        self.is_unknown_path()
    }

    /// Summary cells contain only captured path and known operation. Proven
    /// line delta is appended only when recorded; blank statistics are never
    /// emitted.
    pub fn cells(&self) -> Vec<String> {
        self.cells_with_label(&self.path_label())
    }

    /// Summary cells for a caller-supplied display label (for example a
    /// parent-disambiguated label from [`ChangeList::display_labels`]). The
    /// row identity and recorded fields are unchanged; omitted deltas still
    /// produce no blank or invented statistic cell.
    pub fn cells_with_label(&self, label: &str) -> Vec<String> {
        let mut cells = vec![label.to_owned(), self.operation.label().to_owned()];
        if let Some(delta) = self.line_delta {
            cells.push(delta.label());
        }
        cells
    }

    pub fn path_label(&self) -> String {
        match self.path.as_deref().filter(|path| !path.trim().is_empty()) {
            Some(path) => path.to_owned(),
            None => match self.operation {
                ChangeOperation::Commit => "Commit metadata · no file path".to_owned(),
                ChangeOperation::Checkout => "Checkout activity · no file path".to_owned(),
                ChangeOperation::WorkspaceRevision => {
                    "Workspace revision · no file path".to_owned()
                }
                ChangeOperation::Read => "Read activity · no file path".to_owned(),
                _ => "Edit activity · path not captured".to_owned(),
            },
        }
    }

    /// Exact technical attribution for the References (`#`) toggle. Ordinary
    /// details carry only safe role labels.
    pub fn reference_rows(&self) -> Vec<(&'static str, String)> {
        let mut rows = vec![
            ("Source", self.scope.source.clone()),
            ("Session", self.scope.session.clone()),
        ];
        if let Some(worker) = self.scope.worker.as_deref() {
            rows.push(("Worker", worker.to_owned()));
        }
        for (index, attempt) in self.attempts.iter().enumerate() {
            rows.push((
                if index == 0 {
                    "Attempt"
                } else {
                    "Attempt (continued)"
                },
                attempt.clone(),
            ));
        }
        rows
    }

    pub fn detail_rows(&self) -> Vec<(&'static str, String)> {
        let mut rows = vec![
            ("Path", self.path_label()),
            ("Operation", self.operation.label().to_owned()),
            ("Scope", self.scope_label()),
        ];
        if let Some(delta) = self.line_delta {
            rows.push(("Line delta", delta.label()));
        }
        if let Some((from, to)) = &self.rename {
            rows.push(("Rename", format!("{from} → {to}")));
        }
        if !self.attempts.is_empty() {
            rows.push(("Attempts", self.attempts.len().to_string()));
        }
        rows
    }

    fn scope_label(&self) -> String {
        // Attribution is relative to the selected session; raw owner keys stay
        // out of ordinary detail rows and remain available in references.
        match &self.scope.worker {
            Some(worker) if !worker.is_empty() => "Worker".to_owned(),
            _ => "Main agent".to_owned(),
        }
    }
}

/// One render-ready filtered row. `id` is the exact stable identity supplied
/// by the host and `label` is the parent-disambiguated display label; both
/// survive filtering or row replacement unchanged.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChangeListEntry {
    pub id: String,
    pub label: String,
    pub cells: Vec<String>,
    pub operation: ChangeOperation,
    pub line_delta: Option<LineDelta>,
    pub unknown_path: bool,
    pub selected: bool,
}

/// Rows, filter and selection for one session/scope. Selection follows the
/// exact row identity, not a raw index after filtering.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ChangeList {
    rows: Vec<ChangeRow>,
    filter: String,
    selected: Option<String>,
}

impl ChangeList {
    pub fn new(rows: Vec<ChangeRow>) -> Self {
        let selected = rows.first().map(|row| row.id.clone());
        Self {
            rows,
            filter: String::new(),
            selected,
        }
    }

    pub fn rows(&self) -> &[ChangeRow] {
        &self.rows
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// Replace the loaded rows while preserving an applied filter and an
    /// exact selected row identity when it still exists and remains visible.
    /// Rows arrive in host order; display identities are never re-synthesized.
    pub fn replace_rows(&mut self, rows: Vec<ChangeRow>) {
        let previous = self.selected.take();
        self.rows = rows;
        let visible = self.visible();
        self.selected = previous
            .filter(|id| visible.iter().any(|&index| self.rows[index].id == *id))
            .or_else(|| visible.first().map(|&index| self.rows[index].id.clone()));
    }

    pub fn set_filter(&mut self, query: &str) {
        self.filter = query.to_owned();
        if self.selected_visible_index().is_none() {
            self.selected = self
                .visible()
                .first()
                .map(|&index| self.rows[index].id.clone());
        }
    }

    pub fn visible(&self) -> Vec<usize> {
        let needle = self.filter.trim().to_ascii_lowercase();
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                needle.is_empty()
                    || row
                        .path
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .contains(&needle)
                    || row.path_label().to_ascii_lowercase().contains(&needle)
                    || row.operation.label().to_ascii_lowercase().contains(&needle)
                    || row
                        .scope
                        .worker
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .contains(&needle)
            })
            .map(|(index, _)| index)
            .collect()
    }

    /// Visible rows in display order with stable IDs and display labels.
    pub fn filtered_entries(&self) -> Vec<ChangeListEntry> {
        let labels = self.display_labels();
        let selected = self.selected.as_deref();
        self.visible()
            .into_iter()
            .filter_map(|index| {
                let row = self.rows.get(index)?;
                let label = labels
                    .get(&row.id)
                    .cloned()
                    .unwrap_or_else(|| row.path_label());
                Some(ChangeListEntry {
                    id: row.id.clone(),
                    cells: row.cells_with_label(&label),
                    label,
                    operation: row.operation,
                    line_delta: row.line_delta,
                    unknown_path: row.is_unknown_path(),
                    selected: selected == Some(row.id.as_str()),
                })
            })
            .collect()
    }

    pub fn selected_id(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// Position of the selected row within the filtered/visible rows.
    pub fn selected_position(&self) -> Option<usize> {
        self.selected_visible_index()
    }

    /// Select one visible position by stable row identity. Hidden rows cannot
    /// be selected through the filtered list.
    pub fn select_position(&mut self, position: usize) -> bool {
        let Some(index) = self.visible().get(position).copied() else {
            return false;
        };
        self.selected = Some(self.rows[index].id.clone());
        true
    }

    fn selected_visible_index(&self) -> Option<usize> {
        let selected = self.selected.as_deref()?;
        self.visible()
            .into_iter()
            .position(|index| self.rows[index].id == selected)
    }

    pub fn selected_row(&self) -> Option<&ChangeRow> {
        let selected = self.selected.as_deref()?;
        self.rows.iter().find(|row| row.id == selected)
    }

    pub fn select_id(&mut self, id: &str) -> bool {
        if self.rows.iter().any(|row| row.id == id) {
            self.selected = Some(id.to_owned());
            true
        } else {
            false
        }
    }

    pub fn select_next(&mut self) {
        self.step(1);
    }

    pub fn select_previous(&mut self) {
        self.step(-1);
    }

    fn step(&mut self, direction: isize) {
        let visible = self.visible();
        if visible.is_empty() {
            self.selected = None;
            return;
        }
        let current = self.selected_visible_index();
        let next = match (current, direction) {
            (Some(index), 1) => (index + 1).min(visible.len() - 1),
            (Some(index), -1) => index.saturating_sub(1),
            (None, 1) => 0,
            (None, _) => visible.len() - 1,
            _ => 0,
        };
        self.selected = Some(self.rows[visible[next]].id.clone());
    }

    /// Display labels distinguish equal basenames by parent path. Ambiguity
    /// is resolved from the loaded rows only; no repository path is read.
    pub fn display_labels(&self) -> BTreeMap<String, String> {
        let mut by_basename: BTreeMap<&str, Vec<&ChangeRow>> = BTreeMap::new();
        for row in &self.rows {
            if let Some(path) = row.path.as_deref().filter(|path| !path.trim().is_empty()) {
                by_basename.entry(basename(path)).or_default().push(row);
            }
        }
        let mut labels = BTreeMap::new();
        for row in &self.rows {
            let label = match row.path.as_deref().filter(|path| !path.trim().is_empty()) {
                Some(path) => {
                    let ambiguous = by_basename
                        .get(basename(path))
                        .is_some_and(|rows| rows.len() > 1);
                    if ambiguous {
                        path.to_owned()
                    } else {
                        basename(path).to_owned()
                    }
                }
                None => row.path_label(),
            };
            labels.insert(row.id.clone(), label);
        }
        labels
    }
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(
        id: &str,
        worker: Option<&str>,
        path: Option<&str>,
        operation: ChangeOperation,
        delta: Option<LineDelta>,
    ) -> ChangeRow {
        ChangeRow {
            id: id.into(),
            scope: ChangeScope {
                source: "legacy.source".into(),
                session: "session-list".into(),
                worker: worker.map(str::to_owned),
            },
            path: path.map(str::to_owned),
            operation,
            line_delta: delta,
            attempts: vec![id.into()],
            rename: None,
        }
    }

    #[test]
    fn list_unknown_path_reports_edit_activity_only_without_invented_totals() {
        let list = ChangeList::new(vec![row(
            "unknown-1",
            None,
            None,
            ChangeOperation::ReportedChange,
            None,
        )]);
        let row = &list.rows()[0];
        assert!(row.is_unknown_path());
        assert!(row.activity_only());
        assert_eq!(row.path_label(), "Edit activity · path not captured");
        assert_eq!(
            row.cells(),
            vec!["Edit activity · path not captured", "Reported change"]
        );
        let details = row.detail_rows();
        assert!(details.iter().all(|(label, _)| *label != "Line delta"));
        assert!(!row.cells().join(" ").contains(" +0"));
        assert!(!row.cells().join(" ").contains(" -0"));
        assert!(row.cells().iter().all(|cell| !cell.trim().is_empty()));
    }

    #[test]
    fn list_known_line_delta_only_appears_when_proven() {
        let list = ChangeList::new(vec![
            row(
                "proven",
                Some("worker-a"),
                Some("src/lib.rs"),
                ChangeOperation::Edit,
                Some(LineDelta {
                    added: 7,
                    removed: 2,
                }),
            ),
            row(
                "proven-zero",
                Some("worker-a"),
                Some("src/empty.rs"),
                ChangeOperation::Patch,
                Some(LineDelta {
                    added: 0,
                    removed: 0,
                }),
            ),
        ]);
        let proven = &list.rows()[0];
        assert_eq!(proven.cells(), vec!["src/lib.rs", "Edit", "+7 -2"]);
        let details = proven.detail_rows();
        assert!(details.contains(&("Line delta", "+7 -2".to_owned())));
        assert_eq!(list.rows()[1].cells()[2], "+0 -0");
    }

    #[test]
    fn list_distinguishes_same_basename_by_parent_and_keeps_unique_basename_short() {
        let list = ChangeList::new(vec![
            row(
                "a",
                None,
                Some("crates/a/src/lib.rs"),
                ChangeOperation::Edit,
                None,
            ),
            row(
                "b",
                Some("worker-b"),
                Some("crates/b/src/lib.rs"),
                ChangeOperation::Edit,
                None,
            ),
            row("c", None, Some("README.md"), ChangeOperation::Create, None),
            row("d", None, None, ChangeOperation::ReportedEdit, None),
        ]);
        let labels = list.display_labels();
        assert_eq!(
            labels.get("a").map(String::as_str),
            Some("crates/a/src/lib.rs")
        );
        assert_eq!(
            labels.get("b").map(String::as_str),
            Some("crates/b/src/lib.rs")
        );
        assert_eq!(labels.get("c").map(String::as_str), Some("README.md"));
        assert_eq!(
            labels.get("d").map(String::as_str),
            Some("Edit activity · path not captured")
        );
    }

    #[test]
    fn list_scope_attribution_uses_safe_labels_and_keeps_exact_keys_in_references() {
        let row = ChangeRow {
            id: "worker-row".into(),
            scope: ChangeScope {
                source: "legacy.source".into(),
                session: "session-list".into(),
                worker: Some("worker-7".into()),
            },
            path: Some("src/lib.rs".into()),
            operation: ChangeOperation::Edit,
            line_delta: None,
            attempts: vec!["event-1:0".into(), "event-2:1".into()],
            rename: None,
        };
        let details = row.detail_rows();
        assert!(
            details
                .iter()
                .any(|(label, value)| *label == "Scope" && value == "Worker")
        );
        assert!(!details.iter().any(|(_, value)| value.contains("worker-7")));
        let references = row.reference_rows();
        assert!(references.contains(&("Source", "legacy.source".into())));
        assert!(references.contains(&("Session", "session-list".into())));
        assert!(references.contains(&("Worker", "worker-7".into())));
        assert!(references.contains(&("Attempt", "event-1:0".into())));
        assert!(
            references
                .iter()
                .any(|(label, value)| *label == "Attempt (continued)" && value == "event-2:1")
        );
    }

    #[test]
    fn list_commit_and_checkout_rows_without_paths_do_not_claim_edit_activity() {
        let commit = row("commit", None, None, ChangeOperation::Commit, None);
        assert_eq!(commit.path_label(), "Commit metadata · no file path");
        let checkout = row("checkout", None, None, ChangeOperation::Checkout, None);
        assert_eq!(checkout.path_label(), "Checkout activity · no file path");
        let workspace = row(
            "workspace",
            None,
            None,
            ChangeOperation::WorkspaceRevision,
            None,
        );
        assert_eq!(workspace.path_label(), "Workspace revision · no file path");
        let edit = row("edit", None, None, ChangeOperation::ReportedEdit, None);
        assert_eq!(edit.path_label(), "Edit activity · path not captured");
        assert_eq!(
            ChangeOperation::Multiple.label(),
            "Multiple recorded operations"
        );
    }

    #[test]
    fn list_filters_by_path_operation_or_worker_and_preserves_selection_identity() {
        let mut list = ChangeList::new(vec![
            row("a", None, Some("src/lib.rs"), ChangeOperation::Edit, None),
            row(
                "b",
                Some("worker-b"),
                Some("tests/lib.rs"),
                ChangeOperation::Create,
                None,
            ),
            row(
                "c",
                Some("worker-c"),
                Some("docs/guide.md"),
                ChangeOperation::Delete,
                None,
            ),
        ]);
        assert_eq!(list.selected_row().unwrap().id, "a");
        list.select_next();
        assert_eq!(list.selected_row().unwrap().id, "b");
        list.set_filter("worker-b");
        assert_eq!(list.visible().len(), 1);
        assert_eq!(list.selected_row().unwrap().id, "b");
        assert_eq!(list.visible()[0], 1);
        list.set_filter("edit");
        assert_eq!(list.visible().len(), 1);
        assert_eq!(
            list.selected_row().unwrap().id,
            "a",
            "selection falls to first visible row when hidden"
        );
        list.set_filter("");
        assert!(list.select_id("c"));
        list.select_previous();
        assert_eq!(list.selected_row().unwrap().id, "b");
        assert!(!list.select_id("missing"));
    }

    #[test]
    fn list_filtered_entries_keep_stable_ids_parent_labels_and_no_blank_stats() {
        let mut list = ChangeList::new(vec![
            row(
                "crate-a",
                None,
                Some("crates/a/src/lib.rs"),
                ChangeOperation::Edit,
                None,
            ),
            row(
                "crate-b",
                Some("worker-b"),
                Some("crates/b/src/lib.rs"),
                ChangeOperation::Edit,
                Some(LineDelta {
                    added: 2,
                    removed: 1,
                }),
            ),
            row(
                "unknown",
                Some("worker-b"),
                None,
                ChangeOperation::ReportedChange,
                None,
            ),
        ]);
        let all = list.filtered_entries();
        assert_eq!(all.len(), 3);
        assert_eq!(
            all.iter()
                .map(|entry| entry.id.as_str())
                .collect::<Vec<_>>(),
            vec!["crate-a", "crate-b", "unknown"]
        );
        assert_eq!(all[0].label, "crates/a/src/lib.rs");
        assert_eq!(all[1].label, "crates/b/src/lib.rs");
        assert_eq!(all[0].cells, vec!["crates/a/src/lib.rs", "Edit"]);
        assert_eq!(all[1].cells, vec!["crates/b/src/lib.rs", "Edit", "+2 -1"]);
        assert_eq!(
            all[2].cells,
            vec!["Edit activity · path not captured", "Reported change"]
        );
        assert!(
            all.iter()
                .all(|entry| entry.cells.iter().all(|c| !c.trim().is_empty()))
        );
        assert_eq!(list.selected_id(), Some("crate-a"));
        assert_eq!(list.selected_position(), Some(0));

        list.set_filter("crates/b");
        let filtered = list.filtered_entries();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, "crate-b");
        assert_eq!(filtered[0].label, "crates/b/src/lib.rs");
        assert!(filtered[0].selected);
        assert_eq!(list.selected_id(), Some("crate-b"));
        assert_eq!(list.selected_position(), Some(0));

        // A basename query returns both files, distinguished by parent path.
        list.set_filter("lib.rs");
        let same_basename = list.filtered_entries();
        assert_eq!(same_basename.len(), 2);
        assert_eq!(same_basename[0].id, "crate-a");
        assert_eq!(same_basename[0].label, "crates/a/src/lib.rs");
        assert_eq!(same_basename[1].id, "crate-b");
        assert_eq!(same_basename[1].label, "crates/b/src/lib.rs");

        // Selection follows stable identity after the filter is cleared and
        // the list is navigated by position.
        list.set_filter("");
        assert_eq!(list.selected_id(), Some("crate-b"));
        assert!(list.select_position(0));
        assert_eq!(list.selected_id(), Some("crate-a"));
        assert!(!list.select_position(3));

        // Filtering matches the honest unknown-path activity label too.
        list.set_filter("path not captured");
        let unknown = list.filtered_entries();
        assert_eq!(unknown.len(), 1);
        assert_eq!(unknown[0].id, "unknown");
        assert!(unknown[0].unknown_path);
    }

    #[test]
    fn list_replace_rows_preserves_selected_identity_and_filter_without_inventing_labels() {
        let mut list = ChangeList::new(vec![
            row("a", None, Some("src/one.rs"), ChangeOperation::Edit, None),
            row(
                "b",
                None,
                Some("docs/README.md"),
                ChangeOperation::Create,
                None,
            ),
        ]);
        list.set_filter("src");
        assert_eq!(list.selected_id(), Some("a"));
        list.replace_rows(vec![
            row("a", None, Some("src/one.rs"), ChangeOperation::Edit, None),
            row(
                "b",
                None,
                Some("tests/README.md"),
                ChangeOperation::Edit,
                None,
            ),
        ]);
        assert_eq!(list.filter(), "src");
        assert_eq!(list.selected_id(), Some("a"));
        assert_eq!(list.filtered_entries().len(), 1);
        assert_eq!(list.filtered_entries()[0].label, "one.rs");

        // A removed selected row falls back to the first visible row instead
        // of keeping a stale identity.
        list.set_filter("");
        list.select_id("b");
        list.replace_rows(vec![
            row("a", None, Some("src/one.rs"), ChangeOperation::Edit, None),
            row("c", None, Some("src/three.rs"), ChangeOperation::Edit, None),
        ]);
        assert_eq!(list.selected_id(), Some("a"));
        assert_eq!(list.selected_position(), Some(0));
        assert!(list.filtered_entries().iter().all(|entry| entry.id != "b"));
    }

    #[test]
    fn list_filtered_labels_disambiguate_same_basename_by_parent_and_keep_unique_short() {
        let list = ChangeList::new(vec![
            row(
                "a",
                None,
                Some("crates/a/src/lib.rs"),
                ChangeOperation::Edit,
                None,
            ),
            row(
                "b",
                None,
                Some("crates/b/src/lib.rs"),
                ChangeOperation::Edit,
                None,
            ),
            row(
                "readme",
                None,
                Some("README.md"),
                ChangeOperation::Edit,
                None,
            ),
        ]);
        let all = list.display_labels();
        assert_eq!(all["a"], "crates/a/src/lib.rs");
        assert_eq!(all["b"], "crates/b/src/lib.rs");
        assert_eq!(all["readme"], "README.md");
        let entries = list.filtered_entries();
        assert_eq!(entries[0].cells[0], "crates/a/src/lib.rs");
        assert_eq!(entries[1].cells[0], "crates/b/src/lib.rs");
        assert_eq!(entries[2].cells[0], "README.md");
        // No aggregate totals or blank statistics cells exist on any row.
        for entry in entries {
            assert!(entry.cells.iter().all(|cell| !cell.trim().is_empty()));
            assert!(!entry.cells.iter().any(|cell| cell.contains("total")));
        }
    }
}
