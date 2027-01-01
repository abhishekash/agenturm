//! One honest state line for empty, loading, denied, stale, incomplete and
//! failed reads. Each state has one specific consequence and, where a real
//! remedy exists, one action. There is no spinner echo or empty side pane.

use crate::theme;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use std::time::Duration;

/// Fast reads should arrive without a loading flash. Callers compare elapsed
/// time against this delay before painting the loading line.
pub(crate) const LOADING_DELAY: Duration = Duration::from_millis(150);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SourceState<'a> {
    Loading {
        subject: &'a str,
    },
    Empty {
        reason: &'a str,
        remedy: Option<&'a str>,
    },
    Denied {
        consequence: &'a str,
        remedy: Option<&'a str>,
    },
    Stale {
        reason: &'a str,
        remedy: Option<&'a str>,
    },
    Incomplete {
        coverage: &'a str,
        remedy: Option<&'a str>,
    },
    Failed {
        consequence: &'a str,
        remedy: Option<&'a str>,
    },
}

impl SourceState<'_> {
    /// A denied read never advertises a retry as if permission could be
    /// regained by trying again. Empty, stale, incomplete and failed states
    /// render a remedy only when the caller actually has one.
    pub(crate) fn retry_available(self) -> bool {
        !matches!(self, Self::Denied { .. } | Self::Loading { .. })
    }

    pub(crate) fn line(self) -> String {
        let clean = |value: &str| crate::visible_text(value.trim());
        let with_remedy = |head: String, remedy: Option<&str>, retry: bool| match remedy
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(remedy) => format!("{head} · {}", clean(remedy)),
            None if retry => format!("{head} · retry available"),
            None => head,
        };
        match self {
            Self::Loading { subject } => format!("Loading {}…", clean(subject)),
            Self::Empty { reason, remedy } => with_remedy(
                format!("Nothing to show · {}", clean(reason)),
                remedy,
                false,
            ),
            Self::Denied {
                consequence,
                remedy,
            } => with_remedy(clean(consequence), remedy, false),
            Self::Stale { reason, remedy } => {
                with_remedy(format!("Stale evidence · {}", clean(reason)), remedy, false)
            }
            Self::Incomplete { coverage, remedy } => with_remedy(
                format!("Partial coverage · {}", clean(coverage)),
                remedy,
                false,
            ),
            Self::Failed {
                consequence,
                remedy,
            } => with_remedy(clean(consequence), remedy, false),
        }
    }
}

/// Show a loading line only after the read has taken long enough to notice.
pub(crate) fn loading_line(subject: &str, elapsed: Duration) -> Option<String> {
    if subject.trim().is_empty() || elapsed < LOADING_DELAY {
        return None;
    }
    Some(SourceState::Loading { subject }.line())
}

/// Render one state line without a second pane, echo or spinner.
#[allow(dead_code)]
pub(crate) fn draw(frame: &mut Frame, area: Rect, state: SourceState<'_>) {
    frame.render_widget(
        Paragraph::new(Line::styled(state.line(), theme::muted())),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_empty_denied_and_stale_states_are_distinct_single_lines() {
        let states = [
            SourceState::Empty {
                reason: "no recorded checks in this scope",
                remedy: Some("run a scoped check"),
            },
            SourceState::Denied {
                consequence: "Prompt body not shown: content access was not granted",
                remedy: Some("ask the owner for access"),
            },
            SourceState::Stale {
                reason: "source revision changed after this page was read",
                remedy: Some("R refresh"),
            },
            SourceState::Incomplete {
                coverage: "older retained page not loaded",
                remedy: Some("] older"),
            },
            SourceState::Failed {
                consequence: "The reader could not verify the captured revision",
                remedy: Some("R retry"),
            },
        ];
        let mut lines = states.iter().map(|state| state.line()).collect::<Vec<_>>();
        lines.sort();
        lines.dedup();
        assert_eq!(lines.len(), states.len());
        for line in lines {
            assert!(!line.contains('\n'));
            assert!(!line.contains('⠋'));
        }
    }

    #[test]
    fn loading_is_delayed_and_never_replaces_fast_content() {
        assert_eq!(loading_line("history", Duration::from_millis(0)), None);
        assert_eq!(
            loading_line("history", LOADING_DELAY - Duration::from_millis(1)),
            None
        );
        assert_eq!(
            loading_line("history", LOADING_DELAY).as_deref(),
            Some("Loading history…")
        );
        assert_eq!(loading_line("", LOADING_DELAY), None);
    }

    #[test]
    fn denied_is_not_advertised_as_retryable_and_never_asks_to_retry() {
        let denied = SourceState::Denied {
            consequence: "prompt text is not authorized for this reader",
            remedy: None,
        };
        assert!(!denied.retry_available());
        let line = denied.line();
        assert!(!line.to_lowercase().contains("retry"), "{line}");
        assert!(
            SourceState::Stale {
                reason: "replaced source",
                remedy: None
            }
            .retry_available()
        );
    }

    #[test]
    fn missing_remedy_is_omitted_not_invented() {
        assert_eq!(
            SourceState::Empty {
                reason: "no recorded MCP calls",
                remedy: None
            }
            .line(),
            "Nothing to show · no recorded MCP calls"
        );
        assert_eq!(
            SourceState::Incomplete {
                coverage: "1 of 3 pages loaded",
                remedy: None
            }
            .line(),
            "Partial coverage · 1 of 3 pages loaded"
        );
    }

    #[test]
    fn state_text_is_sanitized() {
        let line = SourceState::Failed {
            consequence: "bad\u{1b}[31m",
            remedy: None,
        }
        .line();
        assert!(!line.chars().any(char::is_control), "{line:?}");
    }
}
