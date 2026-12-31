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

use agenturm_ui::ReviewEditSelection;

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
