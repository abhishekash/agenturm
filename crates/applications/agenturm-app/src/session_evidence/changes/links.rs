//! Exact request/change/later-check linkage foundation.
//!
//! Foundation for 805 (blocked behind 803 and 804). A link requires exact
//! retained identity within one source/session/worker/turn. No nearest-time
//! linking, no cross-worker linking on a shared path, and no check link
//! without an explicit recorded check fact.

#![allow(dead_code)]

use super::facts::{FileEditFact, FileFactIdentity};
use agenturm_kernel::{Observation, ObservationKind};

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct ExactFactKey {
    pub source_id: String,
    pub session_id: String,
    pub worker_id: Option<String>,
    pub turn_id: String,
    pub operation_id: Option<String>,
    pub event_id: String,
    pub revision: u32,
}

impl ExactFactKey {
    fn from_observation(row: &Observation) -> Option<Self> {
        let session_id = row.identity.session_id.clone()?;
        let turn_id = row.identity.turn_id.clone()?;
        Some(Self {
            source_id: row.harness_id.as_str().to_owned(),
            session_id,
            worker_id: row.identity.worker_id.clone(),
            turn_id,
            operation_id: row.identity.operation_id.clone(),
            event_id: row.event_id.clone(),
            revision: row.revision,
        })
    }

    pub(crate) fn from_change(change: &FileEditFact) -> Option<Self> {
        let FileFactIdentity::Observation(fact) = &change.identity else {
            return None;
        };
        Some(Self {
            source_id: fact.source_id.as_str().to_owned(),
            session_id: fact.session_id.clone()?,
            worker_id: fact.worker_id.clone(),
            turn_id: fact.turn_id.clone()?,
            operation_id: fact.operation_id.clone(),
            event_id: fact.event_id.clone(),
            revision: fact.revision,
        })
    }

    fn same_scope(&self, other: &Self) -> bool {
        self.source_id == other.source_id
            && self.session_id == other.session_id
            && self.worker_id == other.worker_id
            && self.turn_id == other.turn_id
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct LinkedCheck {
    pub key: ExactFactKey,
    pub category: String,
    pub result: String,
    pub observed_at_unix_ns: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ChangeLinkage {
    pub change: ExactFactKey,
    pub request: Option<ExactFactKey>,
    pub later_checks: Vec<LinkedCheck>,
}

impl ChangeLinkage {
    /// Return position for navigating back to the exact originating request.
    pub(crate) fn return_to_request(&self) -> Option<&ExactFactKey> {
        self.request.as_ref()
    }
}

fn request_key_in_scope(
    key: &ExactFactKey,
    change_time: u64,
    evidence: &[&Observation],
) -> Option<ExactFactKey> {
    let mut candidates: Vec<(u64, String, u32, ExactFactKey)> = Vec::new();
    for &row in evidence {
        let ObservationKind::Message { role } = &row.kind else {
            continue;
        };
        if role != "user" {
            continue;
        }
        let Some(candidate) = ExactFactKey::from_observation(row) else {
            continue;
        };
        if !key.same_scope(&candidate) {
            continue;
        }
        // Ordering only inside the exact same turn; a missing/zero time is
        // never guessed as earlier.
        if row.observed_at_unix_ns == 0 || row.observed_at_unix_ns > change_time {
            continue;
        }
        candidates.push((
            row.observed_at_unix_ns,
            row.event_id.clone(),
            row.revision,
            candidate,
        ));
    }
    candidates.sort();
    candidates.pop().map(|(_, _, _, key)| key)
}

fn later_checks_in_scope(
    key: &ExactFactKey,
    change_time: u64,
    evidence: &[&Observation],
) -> Vec<LinkedCheck> {
    let mut checks: Vec<LinkedCheck> = Vec::new();
    for &row in evidence {
        let ObservationKind::Check { category, result } = &row.kind else {
            continue;
        };
        let Some(candidate) = ExactFactKey::from_observation(row) else {
            continue;
        };
        if !key.same_scope(&candidate) {
            continue;
        }
        // A later relevant check must be recorded after the change; equal or
        // missing ordering is not treated as later.
        if row.observed_at_unix_ns <= change_time {
            continue;
        }
        checks.push(LinkedCheck {
            key: candidate,
            category: category.clone(),
            result: result.clone(),
            observed_at_unix_ns: row.observed_at_unix_ns,
        });
    }
    checks.sort_by(|left, right| {
        (
            left.observed_at_unix_ns,
            left.key.event_id.as_str(),
            left.key.revision,
        )
            .cmp(&(
                right.observed_at_unix_ns,
                right.key.event_id.as_str(),
                right.key.revision,
            ))
    });
    checks
}

/// Link exact recorded request and later check facts to one change fact.
pub(crate) fn link_change(
    change: &FileEditFact,
    change_time: u64,
    evidence: &[&Observation],
) -> Option<ChangeLinkage> {
    let key = ExactFactKey::from_change(change)?;
    Some(ChangeLinkage {
        request: request_key_in_scope(&key, change_time, evidence),
        later_checks: later_checks_in_scope(&key, change_time, evidence),
        change: key,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_evidence::changes::facts::{
        EditFactInventory, FileEvidenceKind, FileFactIdentity, RecordedFileAction, RecordedOutcome,
    };
    use agenturm_kernel::work_summary::FactRef;
    use agenturm_kernel::{ExtensionId, ObservationIdentity};

    fn obs(
        event: &str,
        worker: Option<&str>,
        turn: &str,
        at: u64,
        kind: ObservationKind,
    ) -> Observation {
        let mut identity = ObservationIdentity::session("session-links");
        identity.worker_id = worker.map(str::to_owned);
        identity.turn_id = Some(turn.into());
        identity.operation_id = Some("op-links".into());
        Observation {
            harness_id: ExtensionId::parse("harness.synthetic-links").unwrap(),
            event_id: event.into(),
            revision: 0,
            identity,
            observed_at_unix_ns: at,
            kind,
        }
    }

    fn change(event: &str, worker: Option<&str>, turn: &str, at: u64) -> FileEditFact {
        FileEditFact {
            identity: FileFactIdentity::Observation(FactRef {
                source_id: ExtensionId::parse("harness.synthetic-links").unwrap(),
                session_id: Some("session-links".into()),
                worker_id: worker.map(str::to_owned),
                turn_id: Some(turn.into()),
                operation_id: Some("op-links".into()),
                event_id: event.into(),
                revision: 0,
                observed_at_unix_ns: Some(at),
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
        }
    }

    #[test]
    fn links_exact_request_and_later_transitive_checks_only_within_same_worker_and_turn() {
        let rows = vec![
            obs(
                "request",
                Some("worker-a"),
                "turn-a",
                10,
                ObservationKind::Message {
                    role: "user".into(),
                },
            ),
            obs(
                "nearby-other-turn-request",
                Some("worker-a"),
                "turn-b",
                11,
                ObservationKind::Message {
                    role: "user".into(),
                },
            ),
            obs(
                "other-worker-check",
                Some("worker-b"),
                "turn-a",
                40,
                ObservationKind::Check {
                    category: "test".into(),
                    result: "passed".into(),
                },
            ),
        ];
        let edit = change("change", Some("worker-a"), "turn-a", 20);
        let evidence: Vec<&Observation> = rows.iter().collect();
        let linked = link_change(&edit, 20, &evidence).expect("observation change links");
        assert_eq!(
            linked.request.as_ref().map(|key| key.event_id.as_str()),
            Some("request"),
            "other-turn nearer request is never linked"
        );
        assert!(linked.later_checks.is_empty(), "no check recorded yet");
        assert_eq!(
            linked.return_to_request().map(|key| key.event_id.as_str()),
            Some("request")
        );
        // Prevent unused inventory warning while keeping fixture intent clear.
        let _ = EditFactInventory::default();
    }

    #[test]
    fn links_later_exact_check_and_never_crosses_workers_on_the_same_path() {
        let rows = vec![
            obs(
                "request-a",
                Some("worker-a"),
                "turn-a",
                10,
                ObservationKind::Message {
                    role: "user".into(),
                },
            ),
            obs(
                "check-a",
                Some("worker-a"),
                "turn-a",
                30,
                ObservationKind::Check {
                    category: "test".into(),
                    result: "passed".into(),
                },
            ),
            obs(
                "check-other-worker",
                Some("worker-b"),
                "turn-a",
                31,
                ObservationKind::Check {
                    category: "test".into(),
                    result: "passed".into(),
                },
            ),
            obs(
                "check-too-early",
                Some("worker-a"),
                "turn-a",
                15,
                ObservationKind::Check {
                    category: "test".into(),
                    result: "passed".into(),
                },
            ),
        ];
        let evidence: Vec<&Observation> = rows.iter().collect();
        let edit = change("change-a", Some("worker-a"), "turn-a", 20);
        let linked = link_change(&edit, 20, &evidence).unwrap();
        assert_eq!(linked.later_checks.len(), 1);
        assert_eq!(linked.later_checks[0].key.event_id, "check-a");
        assert_eq!(linked.later_checks[0].result, "passed");
        // Worker B's edit never inherits worker A's request or check, but
        // does link its own exact later check.
        let other = change("change-b", Some("worker-b"), "turn-a", 21);
        let other_linked = link_change(&other, 21, &evidence).unwrap();
        assert_eq!(other_linked.request, None);
        assert_eq!(other_linked.later_checks.len(), 1);
        assert_eq!(
            other_linked.later_checks[0].key.event_id,
            "check-other-worker"
        );
    }
}
