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

fn key_reference_rows(prefix: &str, key: &FactKey) -> Vec<(String, String)> {
    let mut rows = vec![
        (format!("{prefix} source"), key.source.clone()),
        (format!("{prefix} session"), key.session.clone()),
    ];
    if let Some(worker) = key.worker.as_deref().filter(|worker| !worker.is_empty()) {
        rows.push((format!("{prefix} worker"), worker.to_owned()));
    }
    if let Some(turn) = key.turn.as_deref().filter(|turn| !turn.is_empty()) {
        rows.push((format!("{prefix} turn"), turn.to_owned()));
    }
    if let Some(operation) = key
        .operation
        .as_deref()
        .filter(|operation| !operation.is_empty())
    {
        rows.push((format!("{prefix} operation"), operation.to_owned()));
    }
    rows.push((format!("{prefix} event"), key.event_id.clone()));
    rows.push((format!("{prefix} revision"), key.revision.to_string()));
    rows
}

impl LinkedChange {
    /// Safe ordinary detail rows for a linked change. Only recorded facts
    /// produce a row; unresolved requests or checks are omitted rather than
    /// rendered as filler. Raw identifiers stay out of these values and live
    /// in [`Self::reference_rows`].
    pub fn detail_rows(&self) -> Vec<(&'static str, String)> {
        let mut rows = Vec::new();
        if self.request.is_some() {
            rows.push(("Request", "User request in this turn".to_owned()));
        }
        for check in &self.later_checks {
            rows.push((
                "Later check",
                format!("{} · {}", check.check.category, check.check.outcome.label()),
            ));
        }
        rows.push((
            "Return position",
            if self.request.is_some() {
                "Originating user request".to_owned()
            } else {
                "Selected change".to_owned()
            },
        ));
        rows
    }

    /// Exact technical references for the request, later checks, change and
    /// return position. These are the only place raw identifiers appear.
    pub fn reference_rows(&self) -> Vec<(String, String)> {
        let mut rows = Vec::new();
        if let Some(request) = &self.request {
            rows.extend(key_reference_rows("Request", &request.key));
        }
        for (index, check) in self.later_checks.iter().enumerate() {
            let prefix = if self.later_checks.len() == 1 {
                "Check".to_owned()
            } else {
                format!("Check {}", index + 1)
            };
            rows.extend(key_reference_rows(&prefix, &check.check.key));
            rows.push((format!("{prefix} category"), check.check.category.clone()));
            rows.push((
                format!("{prefix} outcome"),
                check.check.outcome.label().to_owned(),
            ));
        }
        rows.extend(key_reference_rows("Change", &self.change.key));
        if let Some(request) = &self.return_position.request {
            rows.push(("Return request".to_owned(), request.identity_label()));
        } else {
            rows.push((
                "Return change".to_owned(),
                self.return_position.change.identity_label(),
            ));
        }
        if let Some(path) = &self.return_position.selected_path {
            rows.push(("Return path".to_owned(), path.clone()));
        }
        rows
    }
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
        assert_eq!(
            linked[0]
                .return_position
                .request
                .as_ref()
                .map(|request| (request.worker.as_deref(), request.event_id.as_str())),
            Some((Some("worker-a"), "request-a"))
        );
        assert_eq!(
            linked[1]
                .return_position
                .request
                .as_ref()
                .map(|request| (request.worker.as_deref(), request.event_id.as_str())),
            Some((Some("worker-b"), "request-b"))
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
        let details = linked[0].detail_rows();
        assert!(details.iter().all(|(label, _)| *label != "Later check"));
        assert!(
            details
                .iter()
                .any(|(label, value)| *label == "Return position" && value == "Selected change")
        );
    }

    #[test]
    fn links_detail_rows_are_safe_and_references_carry_exact_identity() {
        let requests = vec![RequestFact::new(key(
            Some("worker-a"),
            Some("turn-a"),
            "request-a",
            Some(10),
        ))];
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
        ];
        let linked = &link_changes(&requests, &changes, &checks)[0];
        let details = linked.detail_rows();
        assert_eq!(
            details.iter().map(|(label, _)| *label).collect::<Vec<_>>(),
            vec!["Request", "Later check", "Return position"]
        );
        assert_eq!(details[0].1, "User request in this turn");
        assert_eq!(details[1].1, "test · passed");
        assert_eq!(details[2].1, "Originating user request");
        for (_, value) in &details {
            for raw in [
                "request-a",
                "change-a",
                "check-a",
                "worker-a",
                "turn-a",
                "harness.synthetic-links",
                "session-links",
            ] {
                assert!(!value.contains(raw), "{value} leaked {raw}");
            }
        }
        let refs = linked.reference_rows();
        for expected in [
            ("Request source", "harness.synthetic-links"),
            ("Request session", "session-links"),
            ("Request worker", "worker-a"),
            ("Request turn", "turn-a"),
            ("Request event", "request-a"),
            ("Request revision", "0"),
            ("Check event", "check-a"),
            ("Check category", "test"),
            ("Check outcome", "passed"),
            ("Change event", "change-a"),
            ("Return path", "src/lib.rs"),
        ] {
            assert!(
                refs.iter()
                    .any(|(label, value)| label == expected.0 && value == expected.1),
                "missing {expected:?} in {refs:?}"
            );
        }
        assert!(
            refs.iter()
                .any(|(label, value)| label == "Return request" && value.contains("request-a"))
        );
        assert_eq!(
            request_return_position(linked).map(|key| (key.source, key.event_id, key.revision)),
            Some(("harness.synthetic-links".into(), "request-a".into(), 0))
        );
    }
}
