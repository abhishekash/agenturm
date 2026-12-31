//! Authorized revision-bound diff loading.
//!
//! Foundation for 804 (blocked behind 801). The only content path here is the
//! existing authorized `content_preview::reveal_review_edit` proof, which
//! rechecks the exact source/session/worker/turn/operation/event/revision,
//! review snapshot, history identity and source-scoped approval grant before
//! disclosing a verified edit detail. This module never reads the ambient
//! working tree and never runs repository status.
//!
//! Failure categories are returned as safe typed fallbacks; raw error text is
//! never shown because it can include source labels or private details.

#![allow(dead_code)] // Wired into the Changes detail surface by integration work.

use super::facts::{FileEditFact, FileFactIdentity};
use super::projection::ProjectedChangeRow;
use agenturm_kernel::ReadSnapshot;
use agenturm_ui::changes::diff::{DiffFallback as UiDiffFallback, DiffView as AuthorizedDiffView};
use agenturm_ui::{OperationDetailEntry, OperationDetailKind, ReviewEditSelection};

/// Hard bound on one authorized detail before it becomes an honest oversized
/// fallback rather than a partial/unbounded render.
pub(crate) const MAX_AUTHORIZED_DIFF_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AuthorizedDiffFallback {
    /// No current approval grant for this source/content kind.
    Revoked,
    /// The selected exact occurrence/revision is unavailable at the snapshot.
    Missing,
    /// The authorized detail is binary and has no safe text diff.
    Binary,
    /// The authorized detail exceeds the bounded diff budget.
    Oversized,
    /// Another unavailable reason; never a fabricated diff.
    Unavailable,
}

impl AuthorizedDiffFallback {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Revoked => "Diff preview revoked",
            Self::Missing => "Diff unavailable",
            Self::Binary => "Binary file · no text diff",
            Self::Oversized => "Diff too large to display",
            Self::Unavailable => "Diff unavailable",
        }
    }

    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::Revoked => {
                "Preview approval is not active for this source. Grant the file-edit preview again."
            }
            Self::Missing => {
                "This recorded edit is unavailable at the selected revision. Reopen the review or refresh."
            }
            Self::Binary => "This recorded change is binary; no safe text diff is available.",
            Self::Oversized => {
                "This recorded diff exceeds the display limit. Open the review detail or inspect a smaller edit."
            }
            Self::Unavailable => "The recorded diff could not be verified from retained evidence.",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AuthorizedDiffPayload {
    pub source_label: String,
    pub text: String,
}

impl AuthorizedDiffPayload {
    pub(crate) fn source_label(selected: &ReviewEditSelection) -> String {
        let operation = &selected.operation;
        let origin = if operation.label.trim().is_empty() {
            operation.source_id.as_str()
        } else {
            operation.label.trim()
        };
        format!(
            "{origin} · event {} · revision {}",
            operation.event_id, operation.revision
        )
    }
}

struct BoundedWriter {
    bytes: Vec<u8>,
    limit: usize,
    exceeded: bool,
}

impl BoundedWriter {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
            exceeded: false,
        }
    }
}

impl std::io::Write for BoundedWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.bytes.len().saturating_add(buf.len()) > self.limit {
            self.exceeded = true;
            return Ok(buf.len());
        }
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Map a content-preview failure string to a safe typed fallback. The error
/// text is inspected only for classification and is never returned to the UI.
pub(crate) fn classify_authorized_diff_error(error: &str) -> AuthorizedDiffFallback {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if agenturm_content::requires_content_approval(error) {
        return AuthorizedDiffFallback::Revoked;
    }
    let lower = error.to_ascii_lowercase();
    if lower.contains("preview text limit") || lower.contains("exceeds") {
        return AuthorizedDiffFallback::Oversized;
    }
    if lower.contains("unavailable")
        || lower.contains("no verified")
        || lower.contains("selected operation changed")
        || lower.contains("different history")
        || lower.contains("selected review snapshot")
        || lower.contains("not a file edit")
        || lower.contains("cannot open")
        || lower.contains("existing observation database")
    {
        return AuthorizedDiffFallback::Missing;
    }
    AuthorizedDiffFallback::Unavailable
}

/// Decode the verified terminal detail (a JSON-encoded display string) while
/// preserving honest binary/oversized fallbacks. No raw error/content is
/// included in the fallback.
pub(crate) fn decode_authorized_diff_output(
    bytes: &[u8],
    exceeded: bool,
    source_label: String,
) -> Result<AuthorizedDiffPayload, AuthorizedDiffFallback> {
    if exceeded || bytes.len() > MAX_AUTHORIZED_DIFF_BYTES {
        return Err(AuthorizedDiffFallback::Oversized);
    }
    if bytes.contains(&0) {
        return Err(AuthorizedDiffFallback::Binary);
    }
    let raw = std::str::from_utf8(bytes).map_err(|_| AuthorizedDiffFallback::Binary)?;
    let trimmed = raw.trim_end_matches(['\r', '\n']);
    let text = match serde_json::from_str::<String>(trimmed) {
        Ok(text) => text,
        Err(_) => trimmed.to_owned(),
    };
    if text.contains('\0') || text.contains("Binary files ") || text.contains("GIT binary patch") {
        return Err(AuthorizedDiffFallback::Binary);
    }
    Ok(AuthorizedDiffPayload { source_label, text })
}

/// Convert the app fallback into the UI fallback without carrying error text.
pub(crate) fn ui_fallback(fallback: AuthorizedDiffFallback) -> UiDiffFallback {
    match fallback {
        AuthorizedDiffFallback::Revoked => UiDiffFallback::Revoked,
        AuthorizedDiffFallback::Missing => UiDiffFallback::Missing,
        AuthorizedDiffFallback::Binary => UiDiffFallback::Binary,
        AuthorizedDiffFallback::Oversized => UiDiffFallback::Oversized,
        AuthorizedDiffFallback::Unavailable => UiDiffFallback::Unavailable,
    }
}

/// Build a safe UI diff fallback view preserving the original source label.
pub(crate) fn fallback_diff_view(
    original_source_label: impl Into<String>,
    selected_path: Option<&str>,
    fallback: AuthorizedDiffFallback,
) -> AuthorizedDiffView {
    AuthorizedDiffView::fallback(
        original_source_label,
        selected_path.map(str::to_owned),
        ui_fallback(fallback),
    )
}

/// Exact edit-detail selection for one native observation fact. Legacy
/// archive facts keep no native content grant and return `None`.
pub(crate) fn selection_for_edit_fact(
    fact: &FileEditFact,
    snapshot_id: ReadSnapshot,
    history_identity: &str,
    label: &str,
) -> Option<ReviewEditSelection> {
    let FileFactIdentity::Observation(fact_ref) = &fact.identity else {
        return None;
    };
    let session_id = fact_ref.session_id.clone()?;
    let turn_id = fact_ref.turn_id.clone()?;
    let operation_id = fact_ref.operation_id.clone()?;
    if session_id.is_empty() || turn_id.is_empty() || operation_id.is_empty() {
        return None;
    }
    Some(ReviewEditSelection {
        operation: OperationDetailEntry {
            kind: OperationDetailKind::Edit,
            source_id: fact_ref.source_id.as_str().to_owned(),
            session_id,
            worker_id: fact_ref.worker_id.clone(),
            turn_id,
            event_id: fact_ref.event_id.clone(),
            revision: fact_ref.revision,
            operation_id,
            label: label.to_owned(),
        },
        snapshot_id,
        history_identity: history_identity.to_owned(),
    })
}

/// Exact edit-detail selection for one projected Changes row and selected
/// path. Selection uses the row's exact native observation identity; legacy
/// rows surface a safe Missing fallback instead of an unrelated selection.
pub(crate) fn selection_for_change_row(
    row: &ProjectedChangeRow,
    selected_path: Option<&str>,
    snapshot_id: ReadSnapshot,
    history_identity: &str,
    label: &str,
) -> Option<ReviewEditSelection> {
    let fact = row.native_edit_attempt(selected_path)?;
    selection_for_edit_fact(fact, snapshot_id, history_identity, label)
}

fn original_source_label(row: &ProjectedChangeRow, requested: &str) -> String {
    let requested = requested.trim();
    if !requested.is_empty() {
        return requested.to_owned();
    }
    row.scope
        .source_id
        .as_deref()
        .map(str::trim)
        .filter(|source| !source.is_empty())
        .unwrap_or("Recorded file edit")
        .to_owned()
}

fn diff_display_label(row: &ProjectedChangeRow, requested: &str) -> String {
    let origin = original_source_label(row, requested);
    if let Some(fact) = row.attempts.iter().find_map(|fact| match &fact.identity {
        FileFactIdentity::Observation(fact_ref) => Some(fact_ref),
        FileFactIdentity::LegacyArchive(_) => None,
    }) {
        return format!(
            "{origin} · event {} · revision {}",
            fact.event_id, fact.revision
        );
    }
    if let Some(fact) = row.attempts.iter().find_map(|fact| match &fact.identity {
        FileFactIdentity::LegacyArchive(fact_ref) => Some(fact_ref),
        FileFactIdentity::Observation(_) => None,
    }) {
        return format!(
            "{origin} · archive event {}",
            fact.event_id.as_deref().unwrap_or("recorded")
        );
    }
    origin
}

pub(crate) struct ChangeDiffRequest<'a> {
    pub row: &'a ProjectedChangeRow,
    pub selected_path: Option<&'a str>,
    pub snapshot_id: ReadSnapshot,
    pub history_identity: &'a str,
    pub original_label: &'a str,
}

/// Complete authorized diff flow for one Changes row: build the exact
/// selection from the row's native observation identity, load through the
/// existing `content_preview::reveal_review_edit` wrapper, and return a UI
/// `DiffView` (or safe typed fallback). Legacy/no-grant rows never read an
/// ambient working tree.
pub(crate) fn load_projected_row_diff(
    db: &std::path::Path,
    config: &(impl crate::content_preview::ContentSourceConfig + ?Sized),
    request: ChangeDiffRequest<'_>,
    writer: Option<&agenturm_store::Store>,
) -> AuthorizedDiffView {
    let label = diff_display_label(request.row, request.original_label);
    let Some(selection) = selection_for_change_row(
        request.row,
        request.selected_path,
        request.snapshot_id,
        request.history_identity,
        &original_source_label(request.row, request.original_label),
    ) else {
        return fallback_diff_view(
            label,
            request.selected_path,
            AuthorizedDiffFallback::Missing,
        );
    };
    match load_authorized_review_diff(db, config, &selection, writer) {
        Ok(payload) => AuthorizedDiffView::from_authorized_text(
            payload.source_label,
            request.selected_path,
            &payload.text,
        ),
        Err(fallback) => fallback_diff_view(label, request.selected_path, fallback),
    }
}

/// Load one exact authorized review edit through the existing
/// `content_preview::reveal_review_edit` path. No ambient working-tree access.
pub(crate) fn load_authorized_review_diff(
    db: &std::path::Path,
    config: &(impl crate::content_preview::ContentSourceConfig + ?Sized),
    selected: &ReviewEditSelection,
    writer: Option<&agenturm_store::Store>,
) -> Result<AuthorizedDiffPayload, AuthorizedDiffFallback> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let source_label = AuthorizedDiffPayload::source_label(selected);
        let mut buffer = BoundedWriter::new(MAX_AUTHORIZED_DIFF_BYTES);
        match crate::content_preview::reveal_review_edit(db, config, selected, &mut buffer, writer)
        {
            Ok(()) => decode_authorized_diff_output(&buffer.bytes, buffer.exceeded, source_label),
            Err(error) => Err(classify_authorized_diff_error(&error)),
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (db, config, selected, writer);
        Err(AuthorizedDiffFallback::Unavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_fallbacks_have_safe_specific_messages() {
        for (fallback, expected) in [
            (AuthorizedDiffFallback::Revoked, "approval"),
            (AuthorizedDiffFallback::Missing, "revision"),
            (AuthorizedDiffFallback::Binary, "binary"),
            (AuthorizedDiffFallback::Oversized, "limit"),
            (AuthorizedDiffFallback::Unavailable, "retained evidence"),
        ] {
            assert!(fallback.message().to_lowercase().contains(expected));
            assert!(!fallback.message().contains("private"));
        }
    }

    #[test]
    fn diff_error_classification_distinguishes_revoked_missing_and_oversized() {
        assert_eq!(
            classify_authorized_diff_error(
                "Codex file edit preview requires approval for the current source"
            ),
            AuthorizedDiffFallback::Revoked
        );
        assert_eq!(
            classify_authorized_diff_error(
                "The edit is unavailable at the selected Review snapshot"
            ),
            AuthorizedDiffFallback::Missing
        );
        assert_eq!(
            classify_authorized_diff_error("Content is unavailable within the preview text limit"),
            AuthorizedDiffFallback::Oversized
        );
        assert_eq!(
            classify_authorized_diff_error("unexpected private sentinel failure"),
            AuthorizedDiffFallback::Unavailable
        );
    }

    #[test]
    fn diff_fallback_mapping_and_preserved_source_label_are_safe() {
        for (app, ui) in [
            (AuthorizedDiffFallback::Revoked, UiDiffFallback::Revoked),
            (AuthorizedDiffFallback::Missing, UiDiffFallback::Missing),
            (AuthorizedDiffFallback::Binary, UiDiffFallback::Binary),
            (AuthorizedDiffFallback::Oversized, UiDiffFallback::Oversized),
            (
                AuthorizedDiffFallback::Unavailable,
                UiDiffFallback::Unavailable,
            ),
        ] {
            assert_eq!(ui_fallback(app), ui);
            let view =
                fallback_diff_view("Codex · event edit-1 · revision 2", Some("src/lib.rs"), app);
            assert_eq!(view.fallback_reason(), Some(ui));
            assert_eq!(
                view.original_source_label,
                "Codex · event edit-1 · revision 2"
            );
            assert_eq!(view.path.as_deref(), Some("src/lib.rs"));
            assert!(view.lines().is_empty());
            assert!(!view.note().unwrap().contains("private"));
        }
    }

    #[test]
    fn diff_selection_for_native_row_keeps_exact_identity_and_legacy_has_no_grant() {
        use super::super::facts::{
            FileEvidenceKind, LegacyFactRef, RecordedFileAction, RecordedOutcome, RecordedPath,
            RecordedPathRole, RecordedPaths,
        };
        use agenturm_kernel::ExtensionId;
        use agenturm_kernel::work_summary::FactRef;

        let native_fact = FileEditFact {
            identity: FileFactIdentity::Observation(FactRef {
                source_id: ExtensionId::parse("harness.synthetic-804").unwrap(),
                session_id: Some("session-804".into()),
                worker_id: Some("worker-804".into()),
                turn_id: Some("turn-804".into()),
                operation_id: Some("op-804".into()),
                event_id: "edit-event-804".into(),
                revision: 3,
                observed_at_unix_ns: Some(42),
                snapshot_id: None,
            }),
            kind: FileEvidenceKind::ReportedEditCounts,
            action: RecordedFileAction::Edit,
            outcome: RecordedOutcome::Reported,
            counts: Some(super::super::facts::FileEditCounts {
                updated: 1,
                ..Default::default()
            }),
            files: None,
            digest: None,
            artifact_revision: None,
            paths: None,
            rename: None,
            related_tool_result: None,
        };
        let native_row = ProjectedChangeRow {
            id: "row-native".into(),
            scope: super::super::group::ChangeScope {
                source_id: Some("harness.synthetic-804".into()),
                session_id: Some("session-804".into()),
                worker_id: Some("worker-804".into()),
            },
            path: None,
            operation: agenturm_ui::changes::list::ChangeOperation::Edit,
            actions: vec![RecordedFileAction::Edit],
            attempts: vec![native_fact],
            rename: None,
            line_delta: None,
        };
        let selection = selection_for_change_row(
            &native_row,
            None,
            ReadSnapshot::from(9),
            "history-804",
            "Codex",
        )
        .expect("native row selects exact edit occurrence");
        assert_eq!(selection.operation.kind, OperationDetailKind::Edit);
        assert_eq!(selection.operation.source_id, "harness.synthetic-804");
        assert_eq!(selection.operation.session_id, "session-804");
        assert_eq!(selection.operation.worker_id.as_deref(), Some("worker-804"));
        assert_eq!(selection.operation.turn_id, "turn-804");
        assert_eq!(selection.operation.operation_id, "op-804");
        assert_eq!(selection.operation.event_id, "edit-event-804");
        assert_eq!(selection.operation.revision, 3);
        assert_eq!(selection.snapshot_id, ReadSnapshot::from(9));
        assert_eq!(selection.history_identity, "history-804");

        let legacy_fact = FileEditFact {
            identity: FileFactIdentity::LegacyArchive(LegacyFactRef {
                receiver_id: "receiver-804".into(),
                source_id: Some("legacy.source".into()),
                service: None,
                agent_id: None,
                session_id: Some("session-804".into()),
                turn_id: Some("turn-804".into()),
                event_id: Some("legacy-event".into()),
                time_unix_nano: Some(10),
            }),
            kind: FileEvidenceKind::RecordedWrite,
            action: RecordedFileAction::Edit,
            outcome: RecordedOutcome::SucceededReported,
            counts: None,
            files: None,
            digest: None,
            artifact_revision: None,
            paths: Some(RecordedPaths {
                entries: vec![RecordedPath {
                    role: RecordedPathRole::Recorded,
                    path: "src/legacy.rs".into(),
                }],
                complete: true,
            }),
            rename: None,
            related_tool_result: None,
        };
        let legacy_row = ProjectedChangeRow {
            id: "row-legacy".into(),
            scope: super::super::group::ChangeScope {
                source_id: Some("legacy.source".into()),
                session_id: Some("session-804".into()),
                worker_id: None,
            },
            path: Some("src/legacy.rs".into()),
            operation: agenturm_ui::changes::list::ChangeOperation::Edit,
            actions: vec![RecordedFileAction::Edit],
            attempts: vec![legacy_fact],
            rename: None,
            line_delta: None,
        };
        assert!(
            selection_for_change_row(
                &legacy_row,
                Some("src/legacy.rs"),
                ReadSnapshot::from(9),
                "history-804",
                "Legacy archive",
            )
            .is_none(),
            "legacy archive facts never invent a native content grant target"
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    struct NoContentConfig;

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    impl crate::content_preview::ContentSourceConfig for NoContentConfig {
        fn resolve_content_source(
            &self,
            _id: &agenturm_kernel::ExtensionId,
        ) -> Result<agenturm_content::ResolvedSource, String> {
            Err("missing source".into())
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn diff_load_projected_row_uses_existing_authorized_path_and_returns_safe_fallback() {
        use super::super::facts::{
            FileEvidenceKind, LegacyFactRef, RecordedFileAction, RecordedOutcome,
        };
        use super::super::group::ChangeScope;
        use agenturm_kernel::ExtensionId;
        use agenturm_kernel::work_summary::FactRef;

        let row = ProjectedChangeRow {
            id: "row-native".into(),
            scope: ChangeScope {
                source_id: Some("harness.synthetic-804".into()),
                session_id: Some("session-804".into()),
                worker_id: None,
            },
            path: None,
            operation: agenturm_ui::changes::list::ChangeOperation::Edit,
            actions: vec![RecordedFileAction::Edit],
            attempts: vec![FileEditFact {
                identity: FileFactIdentity::Observation(FactRef {
                    source_id: ExtensionId::parse("harness.synthetic-804").unwrap(),
                    session_id: Some("session-804".into()),
                    worker_id: None,
                    turn_id: Some("turn-804".into()),
                    operation_id: Some("op-804".into()),
                    event_id: "edit-event-804".into(),
                    revision: 1,
                    observed_at_unix_ns: Some(1),
                    snapshot_id: None,
                }),
                kind: FileEvidenceKind::ReportedEditCounts,
                action: RecordedFileAction::Edit,
                outcome: RecordedOutcome::Reported,
                counts: Some(super::super::facts::FileEditCounts {
                    updated: 1,
                    ..Default::default()
                }),
                files: None,
                digest: None,
                artifact_revision: None,
                paths: None,
                rename: None,
                related_tool_result: None,
            }],
            rename: None,
            line_delta: None,
        };
        // Missing database/retained evidence goes through reveal_review_edit
        // and returns a safe fallback while preserving the original label.
        let view = load_projected_row_diff(
            std::path::Path::new("/tmp/agenturm-diff-missing-804.sqlite"),
            &NoContentConfig,
            ChangeDiffRequest {
                row: &row,
                selected_path: None,
                snapshot_id: ReadSnapshot::from(1),
                history_identity: "history-804",
                original_label: "Codex",
            },
            None,
        );
        assert_eq!(view.fallback_reason(), Some(UiDiffFallback::Missing));
        assert_eq!(
            view.original_source_label,
            "Codex · event edit-event-804 · revision 1"
        );
        assert!(view.note().unwrap().to_lowercase().contains("revision"));
        assert!(view.lines().is_empty());

        let legacy_row = ProjectedChangeRow {
            id: "row-legacy".into(),
            scope: ChangeScope {
                source_id: Some("legacy.source".into()),
                session_id: Some("session-804".into()),
                worker_id: None,
            },
            path: Some("src/legacy.rs".into()),
            operation: agenturm_ui::changes::list::ChangeOperation::Edit,
            actions: vec![RecordedFileAction::Edit],
            attempts: vec![FileEditFact {
                identity: FileFactIdentity::LegacyArchive(LegacyFactRef {
                    receiver_id: "receiver-804".into(),
                    source_id: Some("legacy.source".into()),
                    service: None,
                    agent_id: None,
                    session_id: Some("session-804".into()),
                    turn_id: Some("turn-804".into()),
                    event_id: Some("legacy-event".into()),
                    time_unix_nano: Some(10),
                }),
                kind: FileEvidenceKind::RecordedWrite,
                action: RecordedFileAction::Edit,
                outcome: RecordedOutcome::SucceededReported,
                counts: None,
                files: None,
                digest: None,
                artifact_revision: None,
                paths: None,
                rename: None,
                related_tool_result: None,
            }],
            rename: None,
            line_delta: None,
        };
        let legacy_view = load_projected_row_diff(
            std::path::Path::new("/tmp/agenturm-diff-missing-804.sqlite"),
            &NoContentConfig,
            ChangeDiffRequest {
                row: &legacy_row,
                selected_path: Some("src/legacy.rs"),
                snapshot_id: ReadSnapshot::from(1),
                history_identity: "history-804",
                original_label: "Legacy archive",
            },
            None,
        );
        assert_eq!(legacy_view.fallback_reason(), Some(UiDiffFallback::Missing));
        assert!(legacy_view.original_source_label.contains("Legacy archive"));
        assert_eq!(legacy_view.path.as_deref(), Some("src/legacy.rs"));
        assert!(legacy_view.lines().is_empty());
    }

    #[test]
    fn diff_output_decode_rejects_oversized_and_binary_and_decodes_json_text() {
        let label = "Recorded Codex edit · event e1 · revision 2".to_owned();
        let encoded = serde_json::to_vec(&"Updated src/lib.rs\n@@ -1 +1 @@\n-old\n+new\n").unwrap();
        let payload = decode_authorized_diff_output(&encoded, false, label.clone()).unwrap();
        assert_eq!(payload.source_label, label);
        assert!(payload.text.contains("+new"));
        assert_eq!(
            decode_authorized_diff_output(b"anything", true, label.clone()).unwrap_err(),
            AuthorizedDiffFallback::Oversized
        );
        assert_eq!(
            decode_authorized_diff_output(
                &vec![b'a'; MAX_AUTHORIZED_DIFF_BYTES + 1],
                false,
                label.clone()
            )
            .unwrap_err(),
            AuthorizedDiffFallback::Oversized
        );
        assert_eq!(
            decode_authorized_diff_output(b"Updated a\n\0binary", false, label.clone())
                .unwrap_err(),
            AuthorizedDiffFallback::Binary
        );
        assert_eq!(
            decode_authorized_diff_output(b"diff --git a/x b/x\nGIT binary patch\n", false, label)
                .unwrap_err(),
            AuthorizedDiffFallback::Binary
        );
    }
}
