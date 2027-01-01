//! Authorized revision-bound diff presentation (foundation for 804).
//!
//! The view is constructed only from a verified edit payload already proven
//! by the existing content grant/revision path. This module never reads the
//! working tree or repository status. Missing or unsafe disclosure becomes an
//! explicit fallback instead of fabricated or partial content.

#![allow(dead_code)]

pub const MAX_DIFF_BYTES: usize = 256 * 1024;
pub const MAX_DIFF_LINES: usize = 4_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiffFallback {
    Revoked,
    Missing,
    Binary,
    Oversized,
    Unavailable,
}

impl DiffFallback {
    pub fn label(self) -> &'static str {
        match self {
            Self::Revoked => "Diff preview revoked",
            Self::Missing => "Diff unavailable",
            Self::Binary => "Binary file · no text diff",
            Self::Oversized => "Diff too large to display",
            Self::Unavailable => "Diff unavailable",
        }
    }

    pub fn message(self) -> &'static str {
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiffLineKind {
    Context,
    Added,
    Removed,
    HunkHeader,
    FileHeader,
    Note,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub text: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DiffState {
    Authorized {
        lines: Vec<DiffLine>,
        note: Option<String>,
    },
    Fallback(DiffFallback),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiffView {
    pub original_source_label: String,
    pub path: Option<String>,
    pub state: DiffState,
    pub truncated: bool,
}

impl DiffView {
    pub fn fallback(
        original_source_label: impl Into<String>,
        path: Option<String>,
        fallback: DiffFallback,
    ) -> Self {
        Self {
            original_source_label: original_source_label.into(),
            path,
            state: DiffState::Fallback(fallback),
            truncated: false,
        }
    }

    /// Parse the exact verified terminal display text produced by the
    /// authorized edit proof. `selected_path` is the exact path whose diff
    /// was requested; any hunk/header for another path is rejected.
    pub fn from_authorized_text(
        original_source_label: impl Into<String>,
        selected_path: Option<&str>,
        text: &str,
    ) -> Self {
        let source_label = original_source_label.into();
        if text.len() > MAX_DIFF_BYTES || text.lines().count() > MAX_DIFF_LINES {
            return Self::fallback(
                source_label,
                selected_path.map(str::to_owned),
                DiffFallback::Oversized,
            );
        }
        if text.contains('\0')
            || text.contains("Binary files ")
            || text.contains("GIT binary patch")
        {
            return Self::fallback(
                source_label,
                selected_path.map(str::to_owned),
                DiffFallback::Binary,
            );
        }
        let mut lines = text.lines();
        let Some(first) = lines.next() else {
            return Self::fallback(
                source_label,
                selected_path.map(str::to_owned),
                DiffFallback::Missing,
            );
        };
        let header = parse_edit_header(first);
        let Some(header) = header else {
            return Self::fallback(
                source_label,
                selected_path.map(str::to_owned),
                DiffFallback::Unavailable,
            );
        };
        let mut path = selected_path.map(str::to_owned).or(header.path.clone());
        if let (Some(selected), Some(header_path)) = (selected_path, header.path.as_deref())
            && normalize_path(selected) != normalize_path(header_path)
        {
            return Self::fallback(
                source_label,
                Some(selected.to_owned()),
                DiffFallback::Unavailable,
            );
        }
        let body: Vec<&str> = lines.collect();
        let mut out = Vec::new();
        let action = if header.action != HeaderAction::PathList
            && body.iter().any(|line| {
                line.starts_with("@@")
                    || line.starts_with("+++ ")
                    || line.starts_with("--- ")
                    || line.starts_with("diff --git ")
            }) {
            HeaderAction::Unified
        } else {
            header.action
        };
        match action {
            HeaderAction::PathList => {
                // Recorded path list with no diff body: show paths as note, no
                // invented diff lines or counts.
                let note = "Recorded paths only · diff unavailable";
                out.push(DiffLine {
                    kind: DiffLineKind::Note,
                    text: first.to_owned(),
                });
                for line in body {
                    if line.trim().is_empty() {
                        continue;
                    }
                    out.push(DiffLine {
                        kind: DiffLineKind::FileHeader,
                        text: line.to_owned(),
                    });
                }
                return Self {
                    original_source_label: source_label,
                    path,
                    state: DiffState::Authorized {
                        lines: out,
                        note: Some(note.to_owned()),
                    },
                    truncated: false,
                };
            }
            HeaderAction::Unified => {
                if let Some(error) =
                    validate_unified_paths(&body, selected_path.or(path.as_deref()))
                {
                    return Self::fallback(source_label, path, error);
                }
                for &line in &body {
                    let kind = unified_line_kind(line);
                    out.push(DiffLine {
                        kind,
                        text: line.to_owned(),
                    });
                }
                if !body.iter().any(|line| {
                    line.starts_with("@@") || line.starts_with("+++") || line.starts_with("---")
                }) {
                    // A content-only edit for Add/Delete is still safe body
                    // text; label its lines as added/removed rather than
                    // implying a unified diff exists.
                    out.clear();
                    for &line in &body {
                        out.push(DiffLine {
                            kind: match action {
                                HeaderAction::Added | HeaderAction::Wrote => DiffLineKind::Added,
                                HeaderAction::Deleted => DiffLineKind::Removed,
                                _ => DiffLineKind::Context,
                            },
                            text: line.to_owned(),
                        });
                    }
                }
            }
            HeaderAction::Added | HeaderAction::Wrote => {
                for line in body {
                    out.push(DiffLine {
                        kind: DiffLineKind::Added,
                        text: line.to_owned(),
                    });
                }
            }
            HeaderAction::Deleted => {
                for line in body {
                    out.push(DiffLine {
                        kind: DiffLineKind::Removed,
                        text: line.to_owned(),
                    });
                }
            }
            HeaderAction::Edited
            | HeaderAction::Moved
            | HeaderAction::Updated
            | HeaderAction::MultiEdited => {
                if body.contains(&"→") {
                    let mut mode_added = false;
                    for line in body {
                        if line == "→" {
                            mode_added = true;
                            continue;
                        }
                        out.push(DiffLine {
                            kind: if mode_added {
                                DiffLineKind::Added
                            } else {
                                DiffLineKind::Removed
                            },
                            text: line.to_owned(),
                        });
                    }
                } else {
                    for line in body {
                        out.push(DiffLine {
                            kind: DiffLineKind::Context,
                            text: line.to_owned(),
                        });
                    }
                }
            }
        }
        if path.is_none() {
            path = header.path.clone();
        }
        let note = out
            .is_empty()
            .then(|| "No diff text recorded · action only".to_owned());
        Self {
            original_source_label: source_label,
            path,
            state: DiffState::Authorized { lines: out, note },
            truncated: false,
        }
    }

    pub fn fallback_reason(&self) -> Option<DiffFallback> {
        match self.state {
            DiffState::Fallback(fallback) => Some(fallback),
            DiffState::Authorized { .. } => None,
        }
    }

    pub fn lines(&self) -> &[DiffLine] {
        match &self.state {
            DiffState::Authorized { lines, .. } => lines,
            DiffState::Fallback(_) => &[],
        }
    }

    pub fn note(&self) -> Option<&str> {
        match &self.state {
            DiffState::Authorized { note, .. } => note.as_deref(),
            DiffState::Fallback(fallback) => Some(fallback.message()),
        }
    }

    pub fn display_header(&self) -> String {
        let path = self.path.as_deref().unwrap_or("path not captured");
        format!("{} · {}", self.original_source_label, path)
    }

    /// Plain lines ready for a modal/inspector renderer: header preserves the
    /// original source label, authorized lines retain context/add/remove
    /// markers, and fallback lines show only the safe specific message.
    pub fn render_lines(&self) -> Vec<String> {
        let mut rendered = vec![self.display_header()];
        match &self.state {
            DiffState::Authorized { lines, note } => {
                rendered.extend(lines.iter().map(|line| line.text.clone()));
                if let Some(note) = note {
                    rendered.push(format!("Note: {note}"));
                }
            }
            DiffState::Fallback(fallback) => {
                rendered.push(format!("{}: {}", fallback.label(), fallback.message()));
            }
        }
        rendered
    }

    /// Count a line delta only when a unified diff hunk and its context/add/
    /// remove lines are present and the verified detail was not truncated.
    /// Content-only or truncated details stay `None`; no total is invented.
    pub fn proven_line_delta(&self) -> Option<super::list::LineDelta> {
        let DiffState::Authorized { lines, .. } = &self.state else {
            return None;
        };
        if lines.iter().any(|line| {
            line.text.contains("(edited detail was truncated)")
                || line.text.contains("(file list was truncated)")
        }) {
            return None;
        }
        if !lines
            .iter()
            .any(|line| line.kind == DiffLineKind::HunkHeader)
        {
            return None;
        }
        let mut added = 0_u32;
        let mut removed = 0_u32;
        for line in lines {
            match line.kind {
                DiffLineKind::Added => {
                    added = added.checked_add(1)?;
                }
                DiffLineKind::Removed => {
                    removed = removed.checked_add(1)?;
                }
                _ => {}
            }
        }
        Some(super::list::LineDelta { added, removed })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HeaderAction {
    Added,
    Deleted,
    Updated,
    Moved,
    Wrote,
    Edited,
    MultiEdited,
    PathList,
    Unified,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct EditHeader {
    action: HeaderAction,
    path: Option<String>,
}

fn parse_edit_header(first: &str) -> Option<EditHeader> {
    let trimmed = first.trim_end();
    if trimmed.starts_with("diff --git ") {
        return Some(EditHeader {
            action: HeaderAction::Unified,
            path: None,
        });
    }
    for (prefix, action) in [
        ("Added ", HeaderAction::Added),
        ("Deleted ", HeaderAction::Deleted),
        ("Updated ", HeaderAction::Updated),
        ("Moved ", HeaderAction::Moved),
        ("Wrote ", HeaderAction::Wrote),
        ("Edited ", HeaderAction::Edited),
        ("Multi-edited ", HeaderAction::MultiEdited),
    ] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            let path = if action == HeaderAction::Moved {
                rest.split_once(" → ").map(|(_, to)| to.trim().to_owned())
            } else {
                Some(rest.trim().to_owned())
            };
            return Some(EditHeader {
                action,
                path: path.filter(|path| !path.is_empty()),
            });
        }
    }
    if trimmed.starts_with("Recorded ") && trimmed.contains("changed paths") {
        return Some(EditHeader {
            action: HeaderAction::PathList,
            path: None,
        });
    }
    None
}

fn normalize_path(path: &str) -> &str {
    path.trim()
        .trim_matches('"')
        .strip_prefix("a/")
        .or_else(|| path.trim().trim_matches('"').strip_prefix("b/"))
        .unwrap_or(path.trim().trim_matches('"'))
}

fn validate_unified_paths(body: &[&str], selected_path: Option<&str>) -> Option<DiffFallback> {
    let selected = selected_path?;
    let selected = normalize_path(selected);
    for line in body {
        let candidate = line
            .strip_prefix("diff --git ")
            .and_then(|rest| rest.split_whitespace().next())
            .or_else(|| {
                line.strip_prefix("+++ ")
                    .or_else(|| line.strip_prefix("--- "))
                    .map(|rest| rest.split('\t').next().unwrap_or(rest))
            })
            .map(normalize_path);
        if let Some(candidate) = candidate
            && candidate != "/dev/null"
            && candidate != selected
        {
            return Some(DiffFallback::Unavailable);
        }
    }
    None
}

fn unified_line_kind(line: &str) -> DiffLineKind {
    if line.starts_with("diff --git ")
        || line.starts_with("--- ")
        || line.starts_with("+++ ")
        || line.starts_with("index ")
    {
        DiffLineKind::FileHeader
    } else if line.starts_with("@@") {
        DiffLineKind::HunkHeader
    } else if line.starts_with('+') {
        DiffLineKind::Added
    } else if line.starts_with('-') {
        DiffLineKind::Removed
    } else if line.starts_with(' ') {
        DiffLineKind::Context
    } else if line.starts_with('\\') {
        DiffLineKind::Note
    } else {
        DiffLineKind::Context
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LABEL: &str = "Recorded Codex edit · event edit-1 · revision 2";

    #[test]
    fn diff_parses_context_added_removed_with_original_source_label() {
        let text = "Updated src/lib.rs\n@@ -1,3 +1,3 @@\n context\n-old\n+new\n more\n";
        let view = DiffView::from_authorized_text(LABEL, Some("src/lib.rs"), text);
        assert_eq!(view.fallback_reason(), None);
        assert_eq!(view.original_source_label, LABEL);
        assert_eq!(view.path.as_deref(), Some("src/lib.rs"));
        assert!(view.display_header().contains(LABEL));
        assert_eq!(
            view.lines()
                .iter()
                .map(|line| line.kind)
                .collect::<Vec<_>>(),
            vec![
                DiffLineKind::HunkHeader,
                DiffLineKind::Context,
                DiffLineKind::Removed,
                DiffLineKind::Added,
                DiffLineKind::Context,
            ]
        );
        assert_eq!(view.lines()[2].text, "-old");
        assert_eq!(view.lines()[3].text, "+new");
    }

    #[test]
    fn diff_rejects_unrelated_hunks_or_other_file_path() {
        for text in [
            "Updated src/lib.rs\n+++ b/src/other.rs\n@@ -1 +1 @@\n-old\n+new\n",
            "Updated src/lib.rs\ndiff --git a/src/other.rs b/src/other.rs\n@@ -1 +1 @@\n-old\n+new\n",
            "Updated src/other.rs\n@@ -1 +1 @@\n-old\n+new\n",
        ] {
            let view = DiffView::from_authorized_text(LABEL, Some("src/lib.rs"), text);
            assert_eq!(
                view.fallback_reason(),
                Some(DiffFallback::Unavailable),
                "{text}"
            );
            assert!(view.lines().is_empty());
            assert!(view.note().unwrap().contains("retained evidence"));
        }
        // A verified diff for exactly the selected path is accepted.
        let accepted = DiffView::from_authorized_text(
            LABEL,
            Some("src/lib.rs"),
            "Updated src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-old\n+new\n",
        );
        assert_eq!(accepted.fallback_reason(), None);
        assert!(
            accepted
                .lines()
                .iter()
                .any(|line| line.kind == DiffLineKind::Added)
        );
    }

    #[test]
    fn diff_binary_and_oversized_give_safe_specific_fallbacks() {
        let binary = DiffView::from_authorized_text(
            LABEL,
            Some("assets/logo.png"),
            "Updated assets/logo.png\nGIT binary patch\nliteral 12\n",
        );
        assert_eq!(binary.fallback_reason(), Some(DiffFallback::Binary));
        assert_eq!(binary.path.as_deref(), Some("assets/logo.png"));
        assert!(binary.note().unwrap().to_lowercase().contains("binary"));
        assert_eq!(binary.lines(), &[]);

        let nul = DiffView::from_authorized_text(LABEL, Some("x.bin"), "Updated x.bin\n\0");
        assert_eq!(nul.fallback_reason(), Some(DiffFallback::Binary));

        let huge = format!("Updated big.txt\n{}", "x".repeat(MAX_DIFF_BYTES + 1));
        let oversized = DiffView::from_authorized_text(LABEL, Some("big.txt"), &huge);
        assert_eq!(oversized.fallback_reason(), Some(DiffFallback::Oversized));
        assert!(oversized.note().unwrap().to_lowercase().contains("limit"));
        assert_eq!(oversized.lines(), &[]);
    }

    #[test]
    fn diff_multiple_context_hunks_resolve_header_path_and_count_only_proven_lines() {
        let text = "Updated src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,2 @@\n context\n-old\n+new\n@@ -10,2 +10,3 @@\n-old two\n+new two\n+added\n context two\n";
        let view = DiffView::from_authorized_text(LABEL, None, text);
        assert_eq!(view.fallback_reason(), None);
        assert_eq!(view.path.as_deref(), Some("src/lib.rs"));
        assert_eq!(
            view.lines()
                .iter()
                .filter(|line| line.kind == DiffLineKind::HunkHeader)
                .count(),
            2
        );
        assert_eq!(
            view.lines()
                .iter()
                .filter(|line| line.kind == DiffLineKind::Context)
                .count(),
            2
        );
        assert_eq!(
            view.proven_line_delta(),
            Some(super::super::list::LineDelta {
                added: 3,
                removed: 2
            })
        );
        // A different selected path rejects the whole view; no hunks leak.
        let mismatch = DiffView::from_authorized_text(LABEL, Some("src/other.rs"), text);
        assert_eq!(mismatch.fallback_reason(), Some(DiffFallback::Unavailable));
        assert!(mismatch.lines().is_empty());
    }

    #[test]
    fn diff_revoked_and_missing_keep_safe_messages_without_payload() {
        for (fallback, expected) in [
            (DiffFallback::Revoked, "approval"),
            (DiffFallback::Missing, "revision"),
            (DiffFallback::Unavailable, "retained evidence"),
        ] {
            let view = DiffView::fallback(LABEL, Some("src/lib.rs".into()), fallback);
            assert_eq!(view.fallback_reason(), Some(fallback));
            assert!(view.note().unwrap().to_lowercase().contains(expected));
            assert_eq!(view.lines(), &[]);
            assert_eq!(view.original_source_label, LABEL);
            assert!(!view.note().unwrap().contains("private"));
            let rendered = view.render_lines();
            assert_eq!(rendered.len(), 2);
            assert!(rendered[0].contains(LABEL));
            assert!(rendered[0].contains("src/lib.rs"));
            assert!(rendered[1].to_lowercase().contains(expected));
            assert!(!rendered.join("\n").contains("private"));
        }
    }

    #[test]
    fn diff_render_lines_keeps_context_and_fallback_specificity() {
        let view = DiffView::from_authorized_text(
            LABEL,
            Some("src/lib.rs"),
            "Updated src/lib.rs\n@@ -1,3 +1,3 @@\n context\n-old\n+new\n more\n",
        );
        let rendered = view.render_lines();
        assert!(rendered[0].contains(LABEL));
        assert_eq!(
            rendered
                .iter()
                .skip(1)
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec!["@@ -1,3 +1,3 @@", " context", "-old", "+new", " more"]
        );
        let oversized = DiffView::fallback(LABEL, Some("big.txt".into()), DiffFallback::Oversized);
        assert!(oversized.render_lines()[1].to_lowercase().contains("limit"));
    }

    #[test]
    fn diff_arrow_edit_content_and_path_list_stay_honest() {
        let arrow = DiffView::from_authorized_text(
            LABEL,
            Some("src/lib.rs"),
            "Edited src/lib.rs\nlet old = 1;\n→\nlet new = 2;",
        );
        assert_eq!(arrow.fallback_reason(), None);
        let kinds: Vec<_> = arrow.lines().iter().map(|line| line.kind).collect();
        assert_eq!(kinds, vec![DiffLineKind::Removed, DiffLineKind::Added]);

        let added = DiffView::from_authorized_text(
            LABEL,
            Some("src/new.rs"),
            "Wrote src/new.rs\nfn main() {}\n",
        );
        assert_eq!(added.lines()[0].kind, DiffLineKind::Added);

        let text = "Updated src/lib.rs\n@@ -1,2 +1,2 @@\n-old\n+new\n context\n";
        let delta_view = DiffView::from_authorized_text(LABEL, Some("src/lib.rs"), text);
        assert_eq!(
            delta_view.proven_line_delta(),
            Some(super::super::list::LineDelta {
                added: 1,
                removed: 1
            })
        );
        let truncated = DiffView::from_authorized_text(
            LABEL,
            Some("src/lib.rs"),
            "Updated src/lib.rs\n@@ -1 +1 @@\n-old\n+new\n(edited detail was truncated)",
        );
        assert_eq!(truncated.proven_line_delta(), None);
        let content_only = DiffView::from_authorized_text(
            LABEL,
            Some("src/new.rs"),
            "Wrote src/new.rs\nfn main() {}\n",
        );
        assert_eq!(
            content_only.proven_line_delta(),
            None,
            "content-only write has no proven hunk delta"
        );

        let path_list = DiffView::from_authorized_text(
            LABEL,
            None,
            "Recorded 2 changed paths (diffs and add/delete counts unavailable)\n/src/a.rs\n/src/b.rs\n",
        );
        assert_eq!(path_list.fallback_reason(), None);
        assert_eq!(
            path_list.note(),
            Some("Recorded paths only · diff unavailable")
        );
        assert_eq!(
            path_list
                .lines()
                .iter()
                .filter(|line| line.kind == DiffLineKind::FileHeader)
                .count(),
            2
        );
        assert!(
            !path_list
                .lines()
                .iter()
                .any(|line| line.kind == DiffLineKind::Added || line.kind == DiffLineKind::Removed)
        );
    }
}
