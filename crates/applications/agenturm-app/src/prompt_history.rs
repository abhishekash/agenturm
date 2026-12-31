//! Bounded prompt-history pages shared by the inspector navigator.
//!
//! The content adapter returns one newest-first, snapshot-pinned window of at
//! most [`agenturm_store::MAX_PROMPT_REFERENCES`] references. This module turns
//! that window into deterministic older pages without re-querying or widening
//! scope, and reports the retained cap so the UI never claims a complete
//! transcript. No prompt grant is needed; `agenturm-content` still proves the
//! exact selected occurrence against the current local source before reading.

use crate::content_preview::PromptReference;
use agenturm_kernel::ExtensionId;
use agenturm_store::Store;
use std::fmt;
use std::path::Path;

pub(crate) const DEFAULT_PROMPT_PAGE: usize = 100;

/// Keyset cursor for one captured request. `event_id` breaks equal timestamps,
/// matching the adapter's newest-first ordering.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PromptCursor {
    pub(crate) observed_at_unix_ns: u64,
    pub(crate) event_id: String,
}

impl PromptCursor {
    pub(crate) fn of(reference: &PromptReference) -> Self {
        Self {
            observed_at_unix_ns: reference.observed_at_unix_ns,
            event_id: reference.event_id.clone(),
        }
    }

    fn older_than(&self, reference: &PromptReference) -> bool {
        reference.observed_at_unix_ns < self.observed_at_unix_ns
            || (reference.observed_at_unix_ns == self.observed_at_unix_ns
                && reference.event_id < self.event_id)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PromptPage {
    /// One page in the adapter's newest-first order.
    pub(crate) requests: Vec<PromptReference>,
    /// References retained in the adapter window, not in the whole session.
    pub(crate) retained: usize,
    pub(crate) retained_cap: usize,
    /// The continued window reached the adapter cap; older history is Activity's.
    pub(crate) limited: bool,
    /// Cursor for the next older page when one exists inside the window.
    pub(crate) older: Option<PromptCursor>,
}

#[cfg(test)]
impl PromptPage {
    pub(crate) fn earlier_available(&self) -> bool {
        self.older.is_some()
    }

    pub(crate) fn page_meta(&self) -> (usize, usize, bool, bool) {
        (
            self.requests.len(),
            self.retained_cap,
            self.earlier_available(),
            self.limited,
        )
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PromptHistoryError {
    MissingIdentity,
    /// The source changed or its capture could not be proven. The reason is
    /// shown verbatim.
    Denied(String),
    /// The capability is not present in this build or mode.
    Unavailable(String),
}

impl fmt::Display for PromptHistoryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingIdentity => {
                formatter.write_str("Prompt history needs a session or agent ID")
            }
            Self::Denied(reason) => formatter.write_str(reason),
            Self::Unavailable(reason) => formatter.write_str(reason),
        }
    }
}

/// Windows the adapter's newest-first bounded references into one older page.
///
/// This is presentation paging over an already retained and proof-checked
/// window: it never broadens scope, never invents a reference and never claims
/// rows beyond the adapter cap.
pub(crate) fn window(
    references: Vec<PromptReference>,
    before: Option<&PromptCursor>,
    page: usize,
    retained_cap: usize,
) -> PromptPage {
    let page = page.max(1);
    let retained_cap = retained_cap.max(1);
    let mut references = references;
    references.sort_by(|left, right| {
        right
            .observed_at_unix_ns
            .cmp(&left.observed_at_unix_ns)
            .then_with(|| right.event_id.cmp(&left.event_id))
            .then_with(|| right.revision.cmp(&left.revision))
    });
    references
        .dedup_by(|left, right| left.event_id == right.event_id && left.revision == right.revision);
    // The adapter normally applies this bound already, but presentation paging
    // must never return a 257th row while claiming a 256-row retained window.
    // Newest references win; older rows are explicitly beyond retention.
    let available = references.len();
    let limited = available >= retained_cap;
    if references.len() > retained_cap {
        references.truncate(retained_cap);
    }
    let retained = references.len();
    let start = before.map_or(0, |cursor| {
        references
            .iter()
            .position(|reference| cursor.older_than(reference))
            .unwrap_or(retained)
    });
    let end = (start + page).min(retained);
    let requests: Vec<_> = references[start..end].to_vec();
    let older = requests
        .last()
        .filter(|_| end < retained)
        .map(PromptCursor::of);
    PromptPage {
        requests,
        retained,
        retained_cap,
        limited,
        older,
    }
}

/// Loads one prompt-history page from the exact local source.
pub(crate) fn scoped_window(
    references: Vec<PromptReference>,
    turn: Option<&str>,
    before: Option<&PromptCursor>,
    page: usize,
) -> PromptPage {
    let references = references
        .into_iter()
        .filter(|reference| turn.is_none_or(|turn| reference.turn_id == turn))
        .collect();
    window(
        references,
        before,
        page,
        agenturm_store::MAX_PROMPT_REFERENCES,
    )
}

/// Loads one prompt-history page from the exact local source.
pub(crate) struct PromptReadScope<'a> {
    pub(crate) source: &'a ExtensionId,
    pub(crate) session: &'a str,
    pub(crate) worker: Option<&'a str>,
    pub(crate) turn: Option<&'a str>,
}

/// Loads one prompt-history page from the exact local source.
pub(crate) fn load_page(
    db: &Path,
    config: &(impl crate::content_preview::ContentSourceConfig + ?Sized),
    scope: PromptReadScope<'_>,
    before: Option<&PromptCursor>,
    page: usize,
    writer: Option<&Store>,
) -> Result<PromptPage, PromptHistoryError> {
    let PromptReadScope {
        source,
        session,
        worker,
        turn,
    } = scope;
    if session.trim().is_empty() {
        return Err(PromptHistoryError::MissingIdentity);
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let references =
            crate::content_preview::list_user_prompts(db, config, source, session, worker, writer)
                .map_err(PromptHistoryError::Denied)?;
        Ok(scoped_window(references, turn, before, page))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (
            db, config, source, session, worker, turn, before, page, writer,
        );
        Err(PromptHistoryError::Unavailable(
            "Prompt history is unavailable on this platform".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(index: usize, timestamp: u64) -> PromptReference {
        PromptReference {
            event_id: format!("event-{index:03}"),
            revision: 0,
            turn_id: format!("turn-{index}"),
            observed_at_unix_ns: timestamp,
            snapshot_id: Some(9.into()),
            history_identity: Some("history".into()),
        }
    }

    #[test]
    fn pages_are_deterministic_newest_first_and_keep_exact_identity() {
        // Adapter order is newest first; timestamps include a tie.
        let references = vec![
            reference(6, 600),
            reference(5, 500),
            reference(4, 400),
            reference(3, 400),
            reference(2, 200),
            reference(1, 100),
        ];
        let first = window(references.clone(), None, 2, 256);
        assert_eq!(
            first
                .requests
                .iter()
                .map(|row| row.event_id.as_str())
                .collect::<Vec<_>>(),
            ["event-006", "event-005"]
        );
        assert!(!first.limited);
        assert!(first.earlier_available());
        let cursor = first.older.clone().unwrap();

        let second = window(references.clone(), Some(&cursor), 2, 256);
        assert_eq!(
            second
                .requests
                .iter()
                .map(|row| row.event_id.as_str())
                .collect::<Vec<_>>(),
            ["event-004", "event-003"]
        );
        let cursor = second.older.clone().unwrap();
        let third = window(references.clone(), Some(&cursor), 2, 256);
        assert_eq!(
            third
                .requests
                .iter()
                .map(|row| row.event_id.as_str())
                .collect::<Vec<_>>(),
            ["event-002", "event-001"]
        );
        assert!(!third.earlier_available());
    }

    #[test]
    fn the_adapter_cap_is_disclosed_and_never_presented_as_a_complete_transcript() {
        let references = (0..256)
            .map(|index| reference(index, u64::try_from(index).unwrap() + 1))
            .collect();
        let page = window(references, None, 100, 256);
        assert!(page.limited);
        assert_eq!(page.retained, 256);
        assert_eq!(page.retained_cap, 256);
        assert_eq!(page.requests.len(), 100);
        assert!(page.earlier_available());
        assert_eq!(page.page_meta(), (100, 256, true, true));
    }

    #[test]
    fn an_empty_exact_scope_is_distinct_from_a_capped_window() {
        let page = window(Vec::new(), None, 100, 256);
        assert!(page.requests.is_empty());
        assert_eq!(page.retained, 0);
        assert!(!page.limited);
        assert!(!page.earlier_available());
    }

    #[test]
    fn duplicates_and_a_missing_cursor_do_not_shift_identity() {
        let references = vec![
            reference(3, 300),
            reference(3, 300),
            reference(2, 200),
            reference(1, 100),
        ];
        let page = window(references, None, 10, 256);
        assert_eq!(page.requests.len(), 3);
        assert!(!page.earlier_available());
        let unknown = PromptCursor {
            observed_at_unix_ns: 250,
            event_id: "event-999".into(),
        };
        let page = window(
            vec![reference(2, 200), reference(1, 100)],
            Some(&unknown),
            10,
            256,
        );
        assert_eq!(page.requests.len(), 2);
        assert!(!page.earlier_available());
    }

    #[test]
    fn the_257th_oldest_request_is_explicitly_beyond_the_retained_window() {
        let references = (0..257)
            .map(|index| reference(index, u64::try_from(index).unwrap() + 1))
            .collect::<Vec<_>>();
        let first = window(references.clone(), None, 100, 256);
        assert_eq!(first.retained, 256);
        assert_eq!(first.retained_cap, 256);
        assert!(first.limited);
        assert_eq!(first.requests.len(), 100);
        assert_eq!(first.requests[0].event_id, "event-256");

        let second = window(references.clone(), first.older.as_ref(), 100, 256);
        assert_eq!(second.requests.len(), 100);
        assert_eq!(second.requests[0].event_id, "event-156");
        let third = window(references, second.older.as_ref(), 100, 256);
        assert_eq!(third.requests.len(), 56);
        assert_eq!(third.requests[55].event_id, "event-001");
        assert!(!third.earlier_available());
        assert!(third.limited);
        let retained_ids = first
            .requests
            .iter()
            .chain(second.requests.iter())
            .chain(third.requests.iter())
            .map(|row| row.event_id.as_str())
            .collect::<Vec<_>>();
        assert!(!retained_ids.contains(&"event-000"));
        assert_eq!(retained_ids.len(), 256);
    }

    #[test]
    fn crossing_the_100_101_page_boundary_is_lossless_in_both_directions() {
        let references = (0..101)
            .map(|index| reference(index, u64::try_from(index).unwrap()))
            .collect::<Vec<_>>();
        let first = window(references.clone(), None, 100, 256);
        let second = window(references.clone(), first.older.as_ref(), 100, 256);
        let forward = first
            .requests
            .iter()
            .chain(second.requests.iter())
            .map(|row| row.event_id.as_str())
            .collect::<Vec<_>>();
        let expected = (0..101)
            .rev()
            .map(|index| format!("event-{index:03}"))
            .collect::<Vec<_>>();
        assert_eq!(forward, expected);
        // Walking back from the oldest retained row to the newest uses the
        // same sorted keys, so the boundary cannot skip or duplicate a row.
        let mut backward = Vec::new();
        let mut cursor = None;
        loop {
            let page = window(references.clone(), cursor.as_ref(), 1, 256);
            if page.requests.is_empty() {
                break;
            }
            backward.extend(page.requests.iter().map(|row| row.event_id.clone()));
            cursor = page.older;
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(backward, expected);
    }

    #[test]
    fn missing_identity_is_reported_before_any_adapter_read() {
        let error = load_page(
            Path::new("/nonexistent"),
            Path::new("/nonexistent"),
            PromptReadScope {
                source: &ExtensionId::parse("harness.fixture").unwrap(),
                session: " ",
                worker: None,
                turn: None,
            },
            None,
            DEFAULT_PROMPT_PAGE,
            None,
        )
        .unwrap_err();
        assert_eq!(error, PromptHistoryError::MissingIdentity);
        assert_eq!(
            error.to_string(),
            "Prompt history needs a session or agent ID"
        );
    }

    #[test]
    fn a_hundred_and_one_prompts_page_deterministically_with_a_timestamp_tie() {
        let references = (0..101)
            .map(|index| {
                // Indices 50 and 51 share one timestamp.
                let timestamp = if index == 51 {
                    50
                } else {
                    u64::try_from(index).unwrap()
                };
                reference(index, timestamp)
            })
            .collect::<Vec<_>>();
        let first = window(
            references.clone(),
            None,
            DEFAULT_PROMPT_PAGE,
            agenturm_store::MAX_PROMPT_REFERENCES,
        );
        assert_eq!(first.requests.len(), 100);
        assert_eq!(first.retained, 101);
        assert!(!first.limited);
        assert_eq!(first.requests[0].event_id, "event-100");
        let tie_left = first
            .requests
            .iter()
            .position(|reference| reference.event_id == "event-051")
            .unwrap();
        let tie_right = first
            .requests
            .iter()
            .position(|reference| reference.event_id == "event-050")
            .unwrap();
        assert_eq!(tie_left + 1, tie_right);
        assert_eq!(
            first.requests[tie_left].observed_at_unix_ns,
            first.requests[tie_right].observed_at_unix_ns
        );
        let cursor = first.older.clone().unwrap();
        let second = window(
            references.clone(),
            Some(&cursor),
            DEFAULT_PROMPT_PAGE,
            agenturm_store::MAX_PROMPT_REFERENCES,
        );
        assert_eq!(second.requests.len(), 1);
        assert_eq!(second.requests[0].event_id, "event-000");
        assert!(!second.earlier_available());
        let all = first
            .requests
            .iter()
            .chain(second.requests.iter())
            .map(|reference| reference.event_id.clone())
            .collect::<Vec<_>>();
        let expected = (0..101)
            .rev()
            .map(|index| format!("event-{index:03}"))
            .collect::<Vec<_>>();
        assert_eq!(all, expected);

        let exact_turn = scoped_window(
            references.clone(),
            Some("turn-42"),
            None,
            DEFAULT_PROMPT_PAGE,
        );
        assert_eq!(exact_turn.requests.len(), 1);
        assert_eq!(exact_turn.requests[0].turn_id, "turn-42");
        let wrong_turn = scoped_window(references, Some("turn-042"), None, DEFAULT_PROMPT_PAGE);
        assert!(wrong_turn.requests.is_empty());
    }
}
