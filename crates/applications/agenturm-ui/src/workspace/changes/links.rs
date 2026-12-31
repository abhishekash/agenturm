//! Exact request → change → later check linkage (foundation for 805).
//!
//! Only explicit retained facts with exact identity participate. There is no
//! nearest-time heuristic: source, session, worker and turn must all match
//! exactly, recorded timestamps must establish order, checks must be explicit
//! known outcomes, and two workers on one path can never cross-link.

#![allow(dead_code)]

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct FactKey {
    pub source: String,
    pub session: String,
    pub worker: Option<String>,
    pub turn: Option<String>,
    pub operation: Option<String>,
    pub event_id: String,
    pub revision: u32,
    /// `None` means the fact did not record a usable time; ordering is then
    /// unknown and never guessed.
    pub observed_at_unix_ns: Option<u64>,
}

impl FactKey {
    fn exact_turn_scope(&self, other: &Self) -> bool {
        self.source == other.source
            && self.session == other.session
            && self.worker == other.worker
            && self.turn.is_some()
            && self.turn == other.turn
    }

    pub fn identity_label(&self) -> String {
        format!(
            "{} · event {} · revision {}",
            self.source, self.event_id, self.revision
        )
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RequestFact {
    pub key: FactKey,
}

impl RequestFact {
    pub fn new(key: FactKey) -> Self {
        Self { key }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChangeFact {
    pub key: FactKey,
    pub path: Option<String>,
    pub operation: String,
}

impl ChangeFact {
    pub fn new(key: FactKey, path: Option<String>, operation: impl Into<String>) -> Self {
        Self {
            key,
            path,
            operation: operation.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CheckOutcome {
    Passed,
    Failed,
}

impl CheckOutcome {
    pub fn label(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
        }
    }
}

/// A check is linkable only when an explicit retained check fact has a known
/// outcome. Unknown or absent checks are never synthesized.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CheckFact {
    pub key: FactKey,
    pub category: String,
    pub outcome: CheckOutcome,
}

impl CheckFact {
    pub fn recorded(key: FactKey, category: impl Into<String>, result: &str) -> Option<Self> {
        let category = category.into();
        if category.trim().is_empty() {
            return None;
        }
        let outcome = match result {
            "passed" => CheckOutcome::Passed,
            "failed" => CheckOutcome::Failed,
            _ => return None,
        };
        Some(Self {
            key,
            category,
            outcome,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LinkedCheck {
    pub check: CheckFact,
    pub after_change: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReturnPosition {
    /// Exact originating request when one exists, so Back returns there.
    pub request: Option<FactKey>,
    pub change: FactKey,
    pub selected_path: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LinkedChange {
    pub change: ChangeFact,
    pub request: Option<RequestFact>,
    pub later_checks: Vec<LinkedCheck>,
    pub return_position: ReturnPosition,
}

fn latest_request_in_turn(change: &ChangeFact, requests: &[RequestFact]) -> Option<RequestFact> {
    let change_time = change.key.observed_at_unix_ns?;
    let mut candidates: Vec<&RequestFact> = requests
        .iter()
        .filter(|request| {
            let request_time = request.key.observed_at_unix_ns;
            request_time.is_some_and(|time| time <= change_time)
                && request.key.exact_turn_scope(&change.key)
        })
        .collect();
    candidates.sort_by(|left, right| {
        (
            left.key.observed_at_unix_ns,
            left.key.event_id.as_str(),
            left.key.revision,
        )
            .cmp(&(
                right.key.observed_at_unix_ns,
                right.key.event_id.as_str(),
                right.key.revision,
            ))
    });
    candidates.pop().cloned()
}

fn later_checks_in_turn(change: &ChangeFact, checks: &[CheckFact]) -> Vec<LinkedCheck> {
    let Some(change_time) = change.key.observed_at_unix_ns else {
        return Vec::new();
    };
    let mut linked: Vec<LinkedCheck> = checks
        .iter()
        .filter(|check| {
            check
                .key
                .observed_at_unix_ns
                .is_some_and(|time| time > change_time)
                && check.key.exact_turn_scope(&change.key)
        })
        .map(|check| LinkedCheck {
            check: check.clone(),
            after_change: true,
        })
        .collect();
    linked.sort_by(|left, right| {
        (
            left.check.key.observed_at_unix_ns,
            left.check.key.event_id.as_str(),
            left.check.key.revision,
        )
            .cmp(&(
                right.check.key.observed_at_unix_ns,
                right.check.key.event_id.as_str(),
                right.check.key.revision,
            ))
    });
    linked
}

/// Link every supplied change against exact requests and recorded checks.
pub fn link_changes(
    requests: &[RequestFact],
    changes: &[ChangeFact],
    checks: &[CheckFact],
) -> Vec<LinkedChange> {
    changes
        .iter()
        .map(|change| {
            let request = latest_request_in_turn(change, requests);
            let later_checks = later_checks_in_turn(change, checks);
            let return_position = ReturnPosition {
                request: request.as_ref().map(|request| request.key.clone()),
                change: change.key.clone(),
                selected_path: change.path.clone(),
            };
            LinkedChange {
                change: change.clone(),
                request,
                later_checks,
                return_position,
            }
        })
        .collect()
}

/// Return the exact request position for one selected change; `None` when no
/// exact recorded request exists in its turn/worker scope.
pub fn request_return_position(link: &LinkedChange) -> Option<FactKey> {
    link.request.as_ref().map(|request| request.key.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(worker: Option<&str>, turn: Option<&str>, event: &str, at: Option<u64>) -> FactKey {
        FactKey {
            source: "harness.synthetic-links".into(),
            session: "session-links".into(),
            worker: worker.map(str::to_owned),
            turn: turn.map(str::to_owned),
            operation: Some("op-1".into()),
            event_id: event.into(),
            revision: 0,
            observed_at_unix_ns: at,
        }
    }

    #[test]
    fn links_exact_request_change_and_later_relevant_check_with_return_position() {
        let requests = vec![
            RequestFact::new(key(Some("worker-a"), Some("turn-a"), "request-a", Some(10))),
            // Nearby request in another turn must never be borrowed.
            RequestFact::new(key(Some("worker-a"), Some("turn-b"), "request-b", Some(11))),
        ];
        let changes = vec![ChangeFact::new(
            key(Some("worker-a"), Some("turn-a"), "change-a", Some(20)),
            Some("src/lib.rs".into()),
            "Edit",
        )];
        let checks = vec![
            CheckFact::recorded(
                key(Some("worker-a"), Some("turn-a"), "check-a", Some(30)),
                "test",
                "passed",
            )
            .unwrap(),
            CheckFact::recorded(
                key(Some("worker-a"), Some("turn-a"), "check-earlier", Some(15)),
                "test",
                "failed",
            )
            .unwrap(),
            CheckFact::recorded(
                key(
                    Some("worker-b"),
                    Some("turn-a"),
                    "check-other-worker",
                    Some(31),
                ),
                "test",
                "passed",
            )
            .unwrap(),
        ];
        let linked = link_changes(&requests, &changes, &checks);
        assert_eq!(linked.len(), 1);
        let link = &linked[0];
        assert_eq!(link.request.as_ref().unwrap().key.event_id, "request-a");
        assert_eq!(link.later_checks.len(), 1);
        assert_eq!(link.later_checks[0].check.key.event_id, "check-a");
        assert_eq!(link.later_checks[0].check.outcome, CheckOutcome::Passed);
        assert_eq!(request_return_position(link).unwrap().event_id, "request-a");
        assert_eq!(
            link.return_position.selected_path.as_deref(),
            Some("src/lib.rs")
        );
    }

    #[test]
    fn links_two_workers_on_one_file_never_cross_link() {
        let requests = vec![
            RequestFact::new(key(Some("worker-a"), Some("turn-a"), "request-a", Some(10))),
            RequestFact::new(key(Some("worker-b"), Some("turn-a"), "request-b", Some(12))),
        ];
        let changes = vec![
            ChangeFact::new(
                key(Some("worker-a"), Some("turn-a"), "change-a", Some(20)),
                Some("src/shared.rs".into()),
                "Edit",
            ),
            ChangeFact::new(
                key(Some("worker-b"), Some("turn-a"), "change-b", Some(21)),
                Some("src/shared.rs".into()),
                "Edit",
            ),
        ];
        let checks = vec![
            CheckFact::recorded(
                key(Some("worker-a"), Some("turn-a"), "check-a", Some(30)),
                "test",
                "passed",
            )
            .unwrap(),
            CheckFact::recorded(
                key(Some("worker-b"), Some("turn-a"), "check-b", Some(31)),
                "lint",
                "failed",
            )
            .unwrap(),
        ];
        let linked = link_changes(&requests, &changes, &checks);
        assert_eq!(
            linked[0].request.as_ref().unwrap().key.event_id,
            "request-a"
        );
        assert_eq!(
            linked[1].request.as_ref().unwrap().key.event_id,
            "request-b"
        );
        assert_eq!(linked[0].later_checks.len(), 1);
        assert_eq!(linked[0].later_checks[0].check.key.event_id, "check-a");
        assert_eq!(linked[1].later_checks.len(), 1);
        assert_eq!(linked[1].later_checks[0].check.key.event_id, "check-b");
        assert_ne!(
            linked[0].return_position.request,
            linked[1].return_position.request
        );
    }

    #[test]
    fn links_no_check_link_without_recorded_evidence_or_exact_order() {
        let requests = Vec::new();
        let changes = vec![ChangeFact::new(
            key(None, Some("turn-a"), "change-a", Some(20)),
            None,
            "Reported change",
        )];
        // Unknown check result is not evidence of a known check outcome.
        assert!(
            CheckFact::recorded(
                key(None, Some("turn-a"), "unknown", Some(30)),
                "test",
                "unknown"
            )
            .is_none()
        );
        let checks = vec![
            CheckFact::recorded(
                key(None, Some("turn-a"), "missing-time", None),
                "test",
                "passed",
            )
            .unwrap(),
            CheckFact::recorded(
                key(None, Some("turn-b"), "wrong-turn", Some(31)),
                "test",
                "passed",
            )
            .unwrap(),
        ];
        let linked = link_changes(&requests, &changes, &checks);
        assert!(linked[0].request.is_none());
        assert!(linked[0].later_checks.is_empty());
        assert!(linked[0].return_position.request.is_none());
        // A change without a recorded time cannot establish later ordering.
        let timeless = vec![ChangeFact::new(
            key(None, Some("turn-a"), "change-timeless", None),
            None,
            "Edit",
        )];
        let checks = vec![
            CheckFact::recorded(
                key(None, Some("turn-a"), "check-a", Some(30)),
                "test",
                "passed",
            )
            .unwrap(),
        ];
        let linked = link_changes(&requests, &timeless, &checks);
        assert!(linked[0].later_checks.is_empty());
    }
}
