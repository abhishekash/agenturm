//! Local display preference for authenticated native internal review metadata
//! and explicit review-retention composition (notes, excerpts, preview).

use crate::theme;
use std::collections::BTreeSet;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

const MAX_BYTES: u64 = 32;

pub(super) fn path() -> Option<PathBuf> {
    theme::preferences_enabled()
        .then(theme::preference_path)
        .flatten()
        .map(|path| path.with_file_name("include-reviews"))
}

pub(super) fn read(path: &Path) -> bool {
    fn read_value(path: &Path) -> io::Result<bool> {
        let metadata = path.symlink_metadata()?;
        if !metadata.is_file() || metadata.len() > MAX_BYTES {
            return Ok(false);
        }
        let mut contents = Vec::new();
        std::fs::File::open(path)?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut contents)?;
        Ok(contents == b"true\n")
    }
    read_value(path).unwrap_or(false)
}

pub(super) fn update(path: Option<&Path>, include: bool) -> Result<(), String> {
    if let Some(path) = path {
        save(path, include).map_err(|_| "Could not save the internal review display preference")?;
    }
    Ok(())
}

fn save(path: &Path, include: bool) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Missing configuration directory"))?;
    std::fs::create_dir_all(parent)?;
    let temporary = parent.join(format!(".include-reviews-{}.tmp", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary)?;
    let result = (|| {
        writeln!(file, "{include}")?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)?;
        sync_dir(parent)
    })();
    let _ = std::fs::remove_file(temporary);
    result
}

#[cfg(unix)]
fn sync_dir(path: &Path) -> io::Result<()> {
    std::fs::File::open(path)?.sync_all()
}

#[cfg(not(unix))]
fn sync_dir(_: &Path) -> io::Result<()> {
    Ok(())
}

/// Maximum operator-authored review note bytes retained in one draft.
pub(crate) const MAX_REVIEW_NOTE_BYTES: usize = 4096;

/// One item offered for explicit review retention. Protected excerpts can
/// carry grant-controlled or private text; they are never selected by default
/// and are only shown in the inclusion preview after explicit selection,
/// acknowledgment and current authorization.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReviewExcerptChoice {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub source: String,
    pub protected: bool,
    /// Current authorization at this read; revocation removes protected items
    /// from selection and export immediately.
    pub authorized: bool,
}

/// Editable review retention state for notes, excerpt selection and the
/// explicit scope/redaction preview. The committed baseline is immutable until
/// `commit`; `cancel` restores it exactly.
#[derive(Clone, Debug, Eq, PartialEq)]
#[allow(dead_code)] // Wired into workbench review overlays by the central patch request.
pub(crate) struct ReviewComposer {
    scope: String,
    original_note: String,
    draft_note: String,
    original_selection: BTreeSet<String>,
    selection: BTreeSet<String>,
    excerpts: Vec<ReviewExcerptChoice>,
    original_redaction_acknowledged: bool,
    redaction_acknowledged: bool,
}

#[allow(dead_code)] // Wired into workbench review overlays by the central patch request.
impl ReviewComposer {
    pub(crate) fn new(
        scope: impl Into<String>,
        original_note: impl Into<String>,
        original_selection: impl IntoIterator<Item = String>,
        excerpts: Vec<ReviewExcerptChoice>,
    ) -> Self {
        let original_note = original_note.into();
        let mut selection = BTreeSet::new();
        for id in original_selection {
            if let Some(excerpt) = excerpts.iter().find(|excerpt| excerpt.id == id)
                && (!excerpt.protected || excerpt.authorized)
            {
                selection.insert(id);
            }
        }
        Self {
            scope: scope.into(),
            draft_note: original_note.clone(),
            original_note,
            original_selection: selection.clone(),
            selection,
            excerpts,
            original_redaction_acknowledged: false,
            redaction_acknowledged: false,
        }
    }

    pub(crate) fn scope(&self) -> &str {
        &self.scope
    }

    pub(crate) fn note(&self) -> &str {
        &self.draft_note
    }

    pub(crate) fn set_note(&mut self, note: impl Into<String>) {
        let note = note.into();
        self.draft_note = truncate_utf8(&note, MAX_REVIEW_NOTE_BYTES);
    }

    pub(crate) fn append_note(&mut self, ch: char) {
        if self.draft_note.len() + ch.len_utf8() <= MAX_REVIEW_NOTE_BYTES {
            self.draft_note.push(ch);
        }
    }

    pub(crate) fn backspace_note(&mut self) {
        self.draft_note.pop();
    }

    pub(crate) fn excerpts(&self) -> &[ReviewExcerptChoice] {
        &self.excerpts
    }

    pub(crate) fn is_selected(&self, id: &str) -> bool {
        self.selection.contains(id)
    }

    pub(crate) fn note_edited(&self) -> bool {
        self.draft_note != self.original_note
    }

    pub(crate) fn dirty(&self) -> bool {
        self.draft_note != self.original_note
            || self.selection != self.original_selection
            || self.redaction_acknowledged != self.original_redaction_acknowledged
    }

    pub(crate) fn redaction_acknowledged(&self) -> bool {
        self.redaction_acknowledged
    }

    pub(crate) fn acknowledge_redaction(&mut self, acknowledged: bool) {
        self.redaction_acknowledged = acknowledged;
    }

    /// Explicitly toggle one excerpt. Revoked protected excerpts cannot be
    /// selected again.
    pub(crate) fn toggle_excerpt(&mut self, id: &str) -> bool {
        let Some(excerpt) = self.excerpts.iter().find(|excerpt| excerpt.id == id) else {
            return false;
        };
        if excerpt.protected && !excerpt.authorized {
            self.selection.remove(id);
            return false;
        }
        if !self.selection.remove(id) {
            self.selection.insert(id.to_owned());
        }
        true
    }

    /// Revoke a protected excerpt before export. Its selection is removed at
    /// once and its text will not appear in preview or export.
    pub(crate) fn revoke_excerpt(&mut self, id: &str) -> bool {
        let Some(excerpt) = self.excerpts.iter_mut().find(|excerpt| excerpt.id == id) else {
            return false;
        };
        if !excerpt.protected || !excerpt.authorized {
            return false;
        }
        excerpt.authorized = false;
        self.selection.remove(id);
        self.original_selection.remove(id);
        true
    }

    pub(crate) fn revoke_all_protected(&mut self) -> usize {
        let mut revoked = 0;
        for excerpt in &mut self.excerpts {
            if excerpt.protected && excerpt.authorized {
                excerpt.authorized = false;
                revoked += 1;
            }
            if excerpt.protected {
                self.selection.remove(&excerpt.id);
                self.original_selection.remove(&excerpt.id);
            }
        }
        revoked
    }

    fn included(&self, excerpt: &ReviewExcerptChoice) -> bool {
        self.selection.contains(&excerpt.id)
            && (!excerpt.protected || (excerpt.authorized && self.redaction_acknowledged))
    }

    pub(crate) fn included_excerpts(&self) -> Vec<&ReviewExcerptChoice> {
        self.excerpts
            .iter()
            .filter(|excerpt| self.included(excerpt))
            .collect()
    }

    pub(crate) fn revoked_protected_count(&self) -> usize {
        self.excerpts
            .iter()
            .filter(|excerpt| excerpt.protected && !excerpt.authorized)
            .count()
    }

    pub(crate) fn pending_protected_count(&self) -> usize {
        self.excerpts
            .iter()
            .filter(|excerpt| {
                excerpt.protected
                    && excerpt.authorized
                    && self.selection.contains(&excerpt.id)
                    && !self.redaction_acknowledged
            })
            .count()
    }

    pub(crate) fn unselected_count(&self) -> usize {
        self.excerpts
            .iter()
            .filter(|excerpt| !self.selection.contains(&excerpt.id))
            .count()
    }

    /// Restore the original note, selection and redaction acknowledgment.
    pub(crate) fn cancel(&mut self) {
        self.draft_note = self.original_note.clone();
        self.selection = self.original_selection.clone();
        self.redaction_acknowledged = self.original_redaction_acknowledged;
    }

    /// Persist the current draft as the new baseline. Revoked protected
    /// excerpts are excluded because revocation already removed them.
    pub(crate) fn commit(&mut self) {
        self.original_note = self.draft_note.clone();
        self.original_selection = self.selection.clone();
        self.original_redaction_acknowledged = self.redaction_acknowledged;
    }

    /// Explicit note and excerpts safe to save or export under current
    /// authorization. Protected text is absent unless selected, authorized
    /// and acknowledged.
    pub(crate) fn exportable(&self) -> (String, Vec<ReviewExcerptChoice>) {
        let excerpts = self.included_excerpts().into_iter().cloned().collect();
        (self.draft_note.clone(), excerpts)
    }

    fn shown_identity(&self, excerpt: &ReviewExcerptChoice, include_protected: bool) -> String {
        if excerpt.protected && !include_protected {
            if !excerpt.authorized {
                "protected excerpt · authorization revoked".into()
            } else if self.selection.contains(&excerpt.id) {
                "protected excerpt · acknowledge redaction to preview".into()
            } else {
                "protected excerpt · not selected".into()
            }
        } else {
            format!("{} · {}", excerpt.kind, excerpt.label)
        }
    }

    /// Human-readable inclusion preview used by the workbench. The scope is
    /// always explicit and omissions are counted without disclosing hidden
    /// protected text.
    pub(crate) fn preview_lines(&self) -> Vec<String> {
        let mut lines = vec![
            format!("Scope  {}", self.scope),
            "Redaction  Explicit selection only · protected text requires acknowledgment".into(),
        ];
        let note = if self.draft_note.is_empty() {
            "None".to_owned()
        } else {
            self.draft_note.clone()
        };
        lines.push(format!("Review note  {note}"));
        let included = self.included_excerpts().len();
        lines.push(format!(
            "Selected excerpts  {included} of {} included",
            self.excerpts.len()
        ));
        for excerpt in &self.excerpts {
            let selected = self.included(excerpt);
            let marker = if selected { "[x]" } else { "[ ]" };
            let show_protected = selected && excerpt.authorized && self.redaction_acknowledged;
            let label = self.shown_identity(excerpt, show_protected);
            let source = if excerpt.protected && !show_protected {
                String::new()
            } else {
                format!(" · {}", excerpt.source)
            };
            lines.push(format!("{marker} {label}{source}"));
        }
        let revoked = self.revoked_protected_count();
        if revoked > 0 {
            lines.push(format!(
                "Omitted  {revoked} protected excerpt(s) removed after authorization change"
            ));
        }
        let pending = self.pending_protected_count();
        if pending > 0 {
            lines.push(format!(
                "Authorization pending  {pending} selected protected excerpt(s) withheld until redaction is acknowledged"
            ));
        }
        let unselected = self.unselected_count();
        if unselected > 0 {
            lines.push(format!("Not selected  {unselected} excerpt(s)"));
        }
        lines
    }
}

fn truncate_utf8(value: &str, limit: usize) -> String {
    if value.len() <= limit {
        return value.to_owned();
    }
    let mut end = limit;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_review_visibility_defaults_off_and_survives_reopen() {
        let root = std::env::temp_dir().join(format!(
            "agenturm-test-review-preference-{}",
            std::process::id()
        ));
        let preference = root.join("include-reviews");
        assert!(!read(&preference));
        update(Some(&preference), true).unwrap();
        assert!(read(&preference));
        update(Some(&preference), false).unwrap();
        assert!(!read(&preference));
        std::fs::remove_file(preference).unwrap();
        std::fs::remove_dir(&root).unwrap();
    }

    #[test]
    fn review_visibility_rejects_tampered_or_noncanonical_values() {
        let root = std::env::temp_dir().join(format!(
            "agenturm-test-review-tamper-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let preference = root.join("include-reviews");
        std::fs::write(&preference, b"true\r\n").unwrap();
        assert!(!read(&preference));
        std::fs::write(&preference, b"TRUE\n").unwrap();
        assert!(!read(&preference));
        std::fs::write(&preference, vec![b'x'; MAX_BYTES as usize + 1]).unwrap();
        assert!(!read(&preference));
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            std::fs::remove_file(&preference).unwrap();
            let external = root.join("external");
            std::fs::write(&external, b"true\n").unwrap();
            symlink(&external, &preference).unwrap();
            // A symlink is not treated as an operator preference.
            assert!(!read(&preference));
            // Saving replaces the link itself and never writes through it.
            update(Some(&preference), false).unwrap();
            assert_eq!(std::fs::read(&external).unwrap(), b"true\n");
            assert!(!read(&preference));
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    fn choice(id: &str, label: &str, protected: bool, authorized: bool) -> ReviewExcerptChoice {
        ReviewExcerptChoice {
            id: id.into(),
            kind: "check".into(),
            label: label.into(),
            source: format!("{id} revision 2"),
            protected,
            authorized,
        }
    }

    #[test]
    fn review_preview_uses_explicit_scope_and_never_auto_includes_protected_text() {
        let excerpts = vec![
            choice("check", "Checks passed", false, true),
            choice("private", "PRIVATE-SECRET-NOTE", true, true),
            choice("revoked", "REVOKED-SECRET", true, false),
        ];
        let mut composer = ReviewComposer::new(
            "source=harness.codex · session=session-1 · turn=turn-1 · worker=worker-1 · snapshot=9",
            "original note",
            [],
            excerpts,
        );
        let lines = composer.preview_lines().join("\n");
        assert!(lines.contains("Scope  source=harness.codex · session=session-1 · turn=turn-1 · worker=worker-1 · snapshot=9"), "{lines}");
        assert!(
            lines.contains(
                "Redaction  Explicit selection only · protected text requires acknowledgment"
            ),
            "{lines}"
        );
        assert!(!lines.contains("PRIVATE-SECRET-NOTE"), "{lines}");
        assert!(!lines.contains("REVOKED-SECRET"), "{lines}");
        assert!(composer.exportable().1.is_empty());
        assert!(composer.toggle_excerpt("private"));
        assert!(composer.toggle_excerpt("check"));
        let preview = composer.preview_lines().join("\n");
        assert!(!preview.contains("PRIVATE-SECRET-NOTE"), "{preview}");
        assert!(
            preview.contains("Authorization pending  1 selected protected excerpt"),
            "{preview}"
        );
        assert!(
            preview.contains("[x] check · Checks passed · check revision 2"),
            "{preview}"
        );
        composer.acknowledge_redaction(true);
        let preview = composer.preview_lines().join("\n");
        assert!(preview.contains("PRIVATE-SECRET-NOTE"), "{preview}");
        assert!(
            preview.contains("Selected excerpts  2 of 3 included"),
            "{preview}"
        );
        assert!(
            preview.contains("Omitted  1 protected excerpt(s) removed after authorization change"),
            "{preview}"
        );
        let (_, exported) = composer.exportable();
        assert_eq!(exported.len(), 2);
        assert!(!composer.toggle_excerpt("revoked"));
    }

    #[test]
    fn review_cancel_preserves_original_note_selection_and_preview() {
        let mut composer = ReviewComposer::new(
            "source=harness.codex · session=session-1 · snapshot=9",
            "original decision",
            [String::from("check")],
            vec![
                choice("check", "Checks passed", false, true),
                choice("edit", "Edited file", true, true),
            ],
        );
        composer.cancel();
        let baseline = composer.preview_lines();
        composer.set_note("discard this draft");
        composer.toggle_excerpt("edit");
        composer.acknowledge_redaction(true);
        assert!(composer.dirty());
        composer.cancel();
        assert_eq!(composer.note(), "original decision");
        assert_eq!(composer.preview_lines(), baseline);
        assert!(!composer.dirty());
        assert_eq!(composer.exportable().0, "original decision");
        assert_eq!(
            composer
                .exportable()
                .1
                .iter()
                .map(|excerpt| excerpt.id.as_str())
                .collect::<Vec<_>>(),
            ["check"]
        );
    }

    #[test]
    fn review_revoking_protected_excerpt_before_export_removes_it_from_preview_and_export() {
        let mut composer = ReviewComposer::new(
            "source=harness.codex · session=session-1 · snapshot=9",
            "retain",
            [],
            vec![
                choice("check", "Checks passed", false, true),
                choice("private", "PRIVATE-SECRET-TEXT", true, true),
            ],
        );
        composer.toggle_excerpt("check");
        composer.toggle_excerpt("private");
        composer.acknowledge_redaction(true);
        assert!(
            composer
                .preview_lines()
                .join("\n")
                .contains("PRIVATE-SECRET-TEXT")
        );
        assert!(composer.revoke_excerpt("private"));
        let preview = composer.preview_lines().join("\n");
        assert!(!preview.contains("PRIVATE-SECRET-TEXT"), "{preview}");
        assert!(preview.contains("authorization revoked"), "{preview}");
        assert!(
            preview.contains("Omitted  1 protected excerpt(s)"),
            "{preview}"
        );
        assert!(!composer.toggle_excerpt("private"));
        let (_, exported) = composer.exportable();
        assert_eq!(
            exported
                .iter()
                .map(|excerpt| excerpt.id.as_str())
                .collect::<Vec<_>>(),
            ["check"]
        );
        composer.commit();
        assert_eq!(composer.revoke_all_protected(), 0);
        assert!(
            composer
                .exportable()
                .1
                .iter()
                .all(|excerpt| excerpt.id != "private")
        );
    }
}
