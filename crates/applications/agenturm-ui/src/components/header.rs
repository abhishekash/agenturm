//! Shared secondary-header presentation.
//!
//! A secondary header answers three questions before anything else: which run
//! or record is selected, where it lives, and what state/age it has. Runtime,
//! worker and update time are only promoted when they distinguish a collision;
//! opaque identifiers stay inside technical references (`#`).

use crate::theme;
use ratatui::text::Line;

/// Decision-relevant fields for one secondary header. Callers pass only
/// display-safe, already-authorized values; this module never reads provider
/// or captured content.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct RecordHeader<'a> {
    pub title: &'a str,
    pub project: Option<&'a str>,
    pub state: Option<&'a str>,
    pub age: Option<&'a str>,
    pub runtime: Option<&'a str>,
    /// True when the loaded roster has another run with the same title and
    /// project, so runtime/worker/update time must disambiguate them.
    pub collision: bool,
    /// Worker marker without exposing the exact worker identifier.
    pub worker: bool,
    /// Human clock of the latest recorded update, shown only for collisions.
    pub updated: Option<&'a str>,
    /// Explicit marker for archived, non-live data.
    pub archive: bool,
}

fn clean(value: &str) -> String {
    crate::visible_text(value.trim())
}

impl RecordHeader<'_> {
    fn title(&self) -> String {
        let title = clean(self.title);
        if title.is_empty() {
            "Untitled run".into()
        } else {
            title
        }
    }

    fn project(&self) -> Option<String> {
        self.project
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(clean)
    }

    fn context_parts(&self) -> Vec<String> {
        let mut parts = Vec::new();
        let title_lower = self.title().to_lowercase();
        let state = self
            .state
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(clean);
        if let Some(state) = state {
            parts.push(state);
        }
        if let Some(age) = self
            .age
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(clean)
        {
            parts.push(age);
        }
        if let Some(runtime) = self
            .runtime
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(clean)
        {
            if !title_lower
                .split(" · ")
                .any(|part| part.eq_ignore_ascii_case(&runtime))
            {
                parts.push(runtime);
            }
        }
        if self.collision {
            if self.worker {
                parts.push("worker".into());
            }
            if let Some(updated) = self
                .updated
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(clean)
            {
                parts.push(format!("updated {updated}"));
            }
        }
        if self.archive {
            parts.push("Archive".into());
        }
        parts
    }
}

/// Build the two-line secondary header for the given terminal width. The
/// project stays on the title line by budgeting it before clipping the title;
/// the context line is clipped whole rather than splitting a field pair.
pub(crate) fn record_header_lines(header: &RecordHeader<'_>, width: u16) -> Vec<Line<'static>> {
    let width = usize::from(width.max(1));
    let budget = width.saturating_sub(1);
    let title = header.title();
    let mut title_line = format!(" {}", theme::clip_cells(&title, budget));
    if let Some(project) = header.project() {
        let title_lower = title.to_lowercase();
        let project_lower = project.to_lowercase();
        if !title_lower.contains(&project_lower) {
            let suffix = format!(" · {project}");
            let suffix_width = ratatui::text::Span::raw(suffix.as_str()).width();
            if suffix_width > 0 && suffix_width + 4 <= budget {
                let title_budget = budget - suffix_width;
                title_line = format!(" {}{}", theme::clip_cells(&title, title_budget), suffix);
            } else if suffix_width <= budget {
                title_line = format!(" {}", theme::clip_cells(&suffix.trim_start(), budget));
            }
        }
    }

    let context = header.context_parts().join(" · ");
    let mut lines = vec![Line::from(title_line)];
    if !context.is_empty() {
        lines.push(Line::from(format!(
            " {}",
            theme::clip_cells(&context, budget)
        )));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rendered(header: &RecordHeader<'_>, width: u16) -> String {
        record_header_lines(header, width)
            .into_iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn two_untitled_same_project_runs_stay_distinct_at_sixty_columns() {
        let first = RecordHeader {
            title: "",
            project: Some("payments-web"),
            state: Some("working"),
            age: Some("2m ago"),
            runtime: Some("Pi"),
            collision: true,
            worker: false,
            updated: Some("14:31"),
            archive: false,
        };
        let second = RecordHeader {
            runtime: Some("Claude Code"),
            updated: Some("14:37"),
            ..first
        };
        let left = rendered(&first, 60);
        let right = rendered(&second, 60);
        assert_ne!(left, right);
        for line in left.lines().chain(right.lines()) {
            assert!(ratatui::text::Span::raw(line).width() <= 60, "{line:?}");
            assert!(!line.contains("7bbdcf41"), "{line}");
        }
        assert!(left.contains("payments-web"));
        assert!(left.contains("working"));
    }

    #[test]
    fn same_runtime_collision_uses_worker_and_update_time() {
        let base = RecordHeader {
            title: "Checkout review",
            project: Some("payments-web"),
            state: Some("completed"),
            age: Some("3m ago"),
            runtime: Some("Pi"),
            collision: true,
            worker: true,
            updated: Some("14:37"),
            archive: false,
        };
        let second = RecordHeader {
            updated: Some("14:39"),
            ..base
        };
        assert_ne!(rendered(&base, 60), rendered(&second, 60));
        let first = rendered(&base, 60);
        assert!(first.contains("worker"));
        assert!(first.contains("updated 14:37"));
    }

    #[test]
    fn non_collision_hides_runtime_duplicates_and_archive_is_explicit() {
        let plain = RecordHeader {
            title: "Checkout review",
            project: Some("payments-web"),
            state: Some("completed"),
            age: Some("2m ago"),
            runtime: None,
            collision: false,
            worker: false,
            updated: None,
            archive: false,
        };
        let title = rendered(&plain, 80);
        assert!(!title.contains("worker"), "{title}");
        assert!(!title.contains("updated"), "{title}");
        let archived = RecordHeader {
            runtime: Some("Pi"),
            archive: true,
            ..plain
        };
        let archived = rendered(&archived, 80);
        assert!(archived.contains("Archive"), "{archived}");
        assert!(archived.contains("Pi"), "{archived}");
    }

    #[test]
    fn title_project_and_runtime_are_not_repeated() {
        let header = RecordHeader {
            title: "Checkout review · payments-web · Pi",
            project: Some("payments-web"),
            state: Some("working"),
            age: Some("2m ago"),
            runtime: Some("Pi"),
            collision: false,
            worker: false,
            updated: None,
            archive: false,
        };
        let text = rendered(&header, 120);
        assert_eq!(text.matches("payments-web").count(), 1, "{text}");
        assert_eq!(text.matches("Pi").count(), 1, "{text}");
    }

    #[test]
    fn control_characters_never_reach_the_header() {
        let header = RecordHeader {
            title: "safe\u{1b}[31m",
            project: Some("proj\u{7}"),
            state: Some("run\u{0}ning"),
            age: Some("1m ago"),
            ..RecordHeader::default()
        };
        let text = rendered(&header, 80);
        for line in text.lines() {
            assert!(!line.chars().any(char::is_control), "{line:?}");
        }
    }
}
