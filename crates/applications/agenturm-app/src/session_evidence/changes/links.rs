//! Exact request/change/later-check linkage projection.
//!
//! Links require exact retained identity within one source/session/worker/turn
//! using the shared `agenturm_ui::changes::links` rules. No nearest-time
//! linking, no cross-worker linking on a shared path, and no check link
//! without an explicit recorded check outcome. Presentation is safe ordinary
//! detail rows plus exact references; raw identifiers stay in references only.

#![allow(dead_code)]

use super::facts::{FileEditFact, FileFactIdentity};
use super::projection::ProjectedChangeRow;
use agenturm_kernel::{MetricRow, Observation, ObservationKind};
use agenturm_ui::changes::links::{
    ChangeFact, CheckFact, FactKey as UiFactKey, LinkedChange, RequestFact as UiRequestFact,
    ReturnPosition, link_changes,
};
use std::collections::BTreeMap;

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

    pub(crate) fn ui_fact_key(&self, observed_at_unix_ns: Option<u64>) -> UiFactKey {
        UiFactKey {
            source: self.source_id.clone(),
            session: self.session_id.clone(),
            worker: self.worker_id.clone(),
            turn: Some(self.turn_id.clone()),
            operation: self.operation_id.clone(),
            event_id: self.event_id.clone(),
            revision: self.revision,
            observed_at_unix_ns,
        }
    }

    pub(crate) fn identity_label(&self) -> String {
        format!(
            "{} · event {} · revision {}",
            self.source_id, self.event_id, self.revision
        )
    }
}

fn exact_key_from_ui(key: &UiFactKey) -> Option<ExactFactKey> {
    Some(ExactFactKey {
        source_id: key.source.clone(),
        session_id: key.session.clone(),
        worker_id: key.worker.clone(),
        turn_id: key.turn.clone()?,
        operation_id: key.operation.clone(),
        event_id: key.event_id.clone(),
        revision: key.revision,
    })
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
    pub request_observed_at_unix_ns: Option<u64>,
    pub later_checks: Vec<LinkedCheck>,
}

impl ChangeLinkage {
    /// Return position for navigating back to the exact originating request.
    pub(crate) fn return_to_request(&self) -> Option<&ExactFactKey> {
        self.request.as_ref()
    }
}

fn latest_evidence<'a>(evidence: &[&'a Observation]) -> Vec<&'a Observation> {
    let mut latest: BTreeMap<(String, String, String), &'a Observation> = BTreeMap::new();
    for &row in evidence {
        let key = (
            row.harness_id.as_str().to_owned(),
            row.identity.session_id.clone().unwrap_or_default(),
            row.event_id.clone(),
        );
        match latest.get(&key) {
            Some(current) if current.revision >= row.revision => {}
            _ => {
                latest.insert(key, row);
            }
        }
    }
    let mut rows: Vec<&'a Observation> = latest.into_values().collect();
    rows.sort_by(|left, right| {
        (
            left.observed_at_unix_ns,
            left.harness_id.as_str(),
            left.event_id.as_str(),
            left.revision,
        )
            .cmp(&(
                right.observed_at_unix_ns,
                right.harness_id.as_str(),
                right.event_id.as_str(),
                right.revision,
            ))
    });
    rows
}

fn ui_fact_key_from_observation(row: &Observation) -> Option<UiFactKey> {
    Some(UiFactKey {
        source: row.harness_id.as_str().to_owned(),
        session: row.identity.session_id.clone()?,
        worker: row.identity.worker_id.clone(),
        turn: row.identity.turn_id.clone(),
        operation: row.identity.operation_id.clone(),
        event_id: row.event_id.clone(),
        revision: row.revision,
        observed_at_unix_ns: (row.observed_at_unix_ns != 0).then_some(row.observed_at_unix_ns),
    })
}

/// Build the exact request and recorded check fact lists from retained
/// observations. Only latest revisions participate; unknown check outcomes
/// and missing/zero times are never linkable.
fn ui_link_inputs(evidence: &[&Observation]) -> (Vec<UiRequestFact>, Vec<CheckFact>) {
    let mut requests = Vec::new();
    let mut checks = Vec::new();
    for row in latest_evidence(evidence) {
        match &row.kind {
            ObservationKind::Message { role } if role == "user" => {
                if let Some(key) = ui_fact_key_from_observation(row)
                    && key.observed_at_unix_ns.is_some()
                {
                    requests.push(UiRequestFact::new(key));
                }
            }
            ObservationKind::Check { category, result } => {
                if let Some(key) = ui_fact_key_from_observation(row)
                    && key.observed_at_unix_ns.is_some()
                    && let Some(check) = CheckFact::recorded(key, category.clone(), result.as_str())
                {
                    checks.push(check);
                }
            }
            _ => {}
        }
    }
    (requests, checks)
}

/// Link exact recorded request and later check facts to one change fact using
/// the shared exact-identity rules.
pub(crate) fn link_change(
    change: &FileEditFact,
    change_time: u64,
    evidence: &[&Observation],
) -> Option<ChangeLinkage> {
    let key = ExactFactKey::from_change(change)?;
    let (requests, checks) = ui_link_inputs(evidence);
    let change_time = (change_time != 0).then_some(change_time);
    let ui_change = ChangeFact::new(key.ui_fact_key(change_time), None, "Change");
    let linked = link_changes(&requests, &[ui_change], &checks)
        .into_iter()
        .next()?;
    Some(ChangeLinkage {
        change: key,
        request: linked
            .request
            .as_ref()
            .and_then(|request| exact_key_from_ui(&request.key)),
        request_observed_at_unix_ns: linked
            .request
            .as_ref()
            .and_then(|request| request.key.observed_at_unix_ns),
        later_checks: linked
            .later_checks
            .iter()
            .filter_map(|check| {
                Some(LinkedCheck {
                    key: exact_key_from_ui(&check.check.key)?,
                    category: check.check.category.clone(),
                    result: check.check.outcome.label().to_owned(),
                    observed_at_unix_ns: check.check.key.observed_at_unix_ns?,
                })
            })
            .collect(),
    })
}

/// App-owned linkage ready for one projected Changes row.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ProjectedChangeLink {
    pub row_id: String,
    pub linked: LinkedChange,
}

impl ProjectedChangeLink {
    pub(crate) fn request(&self) -> Option<&agenturm_ui::changes::links::RequestFact> {
        self.linked.request.as_ref()
    }

    pub(crate) fn later_checks(&self) -> &[agenturm_ui::changes::links::LinkedCheck] {
        &self.linked.later_checks
    }

    pub(crate) fn return_position(&self) -> &ReturnPosition {
        &self.linked.return_position
    }

    /// Safe ordinary detail rows: Request / Later check / Return position.
    /// Absent evidence is omitted, never synthesized.
    pub(crate) fn detail_rows(&self) -> Vec<MetricRow> {
        self.linked
            .detail_rows()
            .into_iter()
            .map(|(label, value)| MetricRow {
                label: label.to_owned(),
                value,
            })
            .collect()
    }

    /// Exact technical references for linked request, check, change and
    /// return position.
    pub(crate) fn reference_rows(&self) -> Vec<MetricRow> {
        self.linked
            .reference_rows()
            .into_iter()
            .map(|(label, value)| MetricRow { label, value })
            .collect()
    }
}

/// Project exact links for projected Changes rows from retained observations.
/// Legacy archive rows have no native observation identity and remain
/// unlinked instead of borrowing another worker's facts.
pub(crate) fn project_change_links(
    rows: &[ProjectedChangeRow],
    evidence: &[&Observation],
) -> BTreeMap<String, ProjectedChangeLink> {
    let (requests, checks) = ui_link_inputs(evidence);
    let mut links = BTreeMap::new();
    for row in rows {
        let fact = row
            .native_edit_attempt(row.path.as_deref())
            .or_else(|| row.native_edit_attempt(None));
        let Some(fact) = fact else {
            continue;
        };
        let FileFactIdentity::Observation(reference) = &fact.identity else {
            continue;
        };
        let Some(key) = ExactFactKey::from_change(fact) else {
            continue;
        };
        let change_time = reference.observed_at_unix_ns.filter(|time| *time != 0);
        let ui_change = ChangeFact::new(
            key.ui_fact_key(change_time),
            row.path.clone(),
            row.operation.label(),
        );
        let Some(linked) = link_changes(&requests, &[ui_change], &checks)
            .into_iter()
            .next()
        else {
            continue;
        };
        links.insert(
            row.id.clone(),
            ProjectedChangeLink {
                row_id: row.id.clone(),
                linked,
            },
        );
    }
    links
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
        let rows = [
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
        let rows = [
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

    fn observation(
        event: &str,
        worker: Option<&str>,
        turn: &str,
        at: u64,
        kind: ObservationKind,
    ) -> Observation {
        obs(event, worker, turn, at, kind)
    }

    fn observation_edit_fact(
        event: &str,
        worker: Option<&str>,
        turn: &str,
        at: u64,
        path: &str,
        revision: u32,
    ) -> FileEditFact {
        use agenturm_kernel::work_summary::FactRef;
        FileEditFact {
            identity: FileFactIdentity::Observation(FactRef {
                source_id: ExtensionId::parse("harness.synthetic-links").unwrap(),
                session_id: Some("session-links".into()),
                worker_id: worker.map(str::to_owned),
                turn_id: Some(turn.into()),
                operation_id: Some("op-links".into()),
                event_id: event.into(),
                revision,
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
            paths: Some(super::super::facts::RecordedPaths {
                entries: vec![super::super::facts::RecordedPath {
                    role: super::super::facts::RecordedPathRole::Recorded,
                    path: path.into(),
                }],
                complete: true,
            }),
            rename: None,
            related_tool_result: None,
        }
    }

    #[test]
    fn links_projection_emits_safe_details_exact_refs_and_return_identity() {
        use crate::session_evidence::changes::projection::ChangeProjection;

        let rows = [
            observation(
                "request-a",
                Some("worker-a"),
                "turn-a",
                10,
                ObservationKind::Message {
                    role: "user".into(),
                },
            ),
            observation(
                "request-other-turn",
                Some("worker-a"),
                "turn-b",
                11,
                ObservationKind::Message {
                    role: "user".into(),
                },
            ),
            observation(
                "edit-a",
                Some("worker-a"),
                "turn-a",
                20,
                ObservationKind::FileEdit(agenturm_kernel::FileEdit {
                    updated: 1,
                    ..Default::default()
                }),
            ),
            observation(
                "check-a",
                Some("worker-a"),
                "turn-a",
                30,
                ObservationKind::Check {
                    category: "test".into(),
                    result: "passed".into(),
                },
            ),
            observation(
                "check-other-worker",
                Some("worker-b"),
                "turn-a",
                31,
                ObservationKind::Check {
                    category: "lint".into(),
                    result: "failed".into(),
                },
            ),
        ];
        let refs: Vec<&Observation> = rows.iter().collect();
        let projection = ChangeProjection::from_observations(&refs, None);
        let row = projection
            .rows
            .iter()
            .find(|row| {
                row.attempts
                    .iter()
                    .any(|fact| fact.identity.event_id() == Some("edit-a"))
            })
            .expect("edit row");
        let link = projection.link_for_row(&row.id).expect("exact native link");
        assert_eq!(
            link.request().map(|request| request.key.event_id.as_str()),
            Some("request-a")
        );
        assert_eq!(link.later_checks().len(), 1);
        assert_eq!(link.later_checks()[0].check.key.event_id, "check-a");
        assert_eq!(link.later_checks()[0].check.outcome.label(), "passed");
        let return_position = link.return_position();
        assert_eq!(
            return_position
                .request
                .as_ref()
                .map(|key| key.event_id.as_str()),
            Some("request-a")
        );
        assert_eq!(return_position.change.event_id, "edit-a");
        assert_eq!(
            return_position
                .request
                .as_ref()
                .and_then(|key| key.observed_at_unix_ns),
            Some(10)
        );
        assert_eq!(
            projection
                .return_position_for_row(&row.id)
                .map(|position| position.change.event_id.as_str()),
            Some("edit-a")
        );
        let (_, filtered) = (
            &projection,
            projection.filtered_presentation("edit activity"),
        );
        assert_eq!(filtered.return_positions.len(), 1);
        assert_eq!(
            filtered.return_positions[0]
                .as_ref()
                .map(|position| position.change.event_id.as_str()),
            Some("edit-a")
        );
        assert_eq!(projection.return_positions().len(), projection.rows.len());
        assert_eq!(
            projection.return_positions()[0]
                .as_ref()
                .and_then(|position| position.request.as_ref())
                .map(|request| request.event_id.as_str()),
            Some("request-a")
        );

        let details = link.detail_rows();
        assert_eq!(
            details
                .iter()
                .map(|row| row.label.as_str())
                .collect::<Vec<_>>(),
            vec!["Request", "Later check", "Return position"]
        );
        assert_eq!(details[0].value, "User request in this turn");
        assert_eq!(details[1].value, "test · passed");
        assert_eq!(details[2].value, "Originating user request");
        for row in &details {
            for raw in [
                "request-a",
                "edit-a",
                "check-a",
                "worker-a",
                "turn-a",
                "harness.synthetic-links",
                "session-links",
            ] {
                assert!(!row.value.contains(raw), "{} leaked {raw}", row.value);
            }
        }
        let references = link.reference_rows();
        for expected in [
            ("Request source", "harness.synthetic-links"),
            ("Request session", "session-links"),
            ("Request worker", "worker-a"),
            ("Request turn", "turn-a"),
            ("Request event", "request-a"),
            ("Check event", "check-a"),
            ("Check category", "test"),
            ("Check outcome", "passed"),
            ("Change event", "edit-a"),
            (
                "Return request",
                "harness.synthetic-links · event request-a · revision 0",
            ),
        ] {
            assert!(
                references
                    .iter()
                    .any(|row| row.label == expected.0 && row.value == expected.1),
                "missing {expected:?} in {references:?}"
            );
        }
        // Presentation carries the same safe details and exact refs.
        let (_, table) = projection.presentation();
        let table_row = table
            .rows
            .iter()
            .find(|row| row.details.iter().any(|detail| detail.label == "Request"))
            .expect("Changes row details include Request");
        assert!(
            table_row.details.iter().any(|detail| {
                detail.label == "Later check" && detail.value == "test · passed"
            })
        );
        let index = table
            .rows
            .iter()
            .position(|row| row.details.iter().any(|detail| detail.label == "Request"))
            .unwrap();
        assert!(table.references[index].iter().any(|reference| {
            reference.label == "Return request" && reference.value.contains("request-a")
        }));
    }

    #[test]
    fn links_projection_two_workers_on_one_file_never_cross_link_and_keep_return_identity() {
        use crate::session_evidence::changes::facts::EditFactInventory;
        use crate::session_evidence::changes::projection::ChangeProjection;

        let rows = [
            observation(
                "request-a",
                Some("worker-a"),
                "turn-a",
                10,
                ObservationKind::Message {
                    role: "user".into(),
                },
            ),
            observation(
                "request-b",
                Some("worker-b"),
                "turn-a",
                12,
                ObservationKind::Message {
                    role: "user".into(),
                },
            ),
            observation(
                "check-a",
                Some("worker-a"),
                "turn-a",
                30,
                ObservationKind::Check {
                    category: "test".into(),
                    result: "passed".into(),
                },
            ),
            observation(
                "check-b",
                Some("worker-b"),
                "turn-a",
                31,
                ObservationKind::Check {
                    category: "lint".into(),
                    result: "failed".into(),
                },
            ),
        ];
        let refs: Vec<&Observation> = rows.iter().collect();
        let inventory = EditFactInventory {
            facts: vec![
                observation_edit_fact("edit-a", Some("worker-a"), "turn-a", 20, "src/shared.rs", 0),
                observation_edit_fact("edit-b", Some("worker-b"), "turn-a", 21, "src/shared.rs", 0),
            ],
            unclassified_file_operations: Vec::new(),
        };
        let projection = ChangeProjection::from_inventory(&inventory).with_links(&refs);
        let shared = projection.rows_for_path("src/shared.rs");
        assert_eq!(shared.len(), 2, "two exact worker scopes stay separate");
        let worker_a = shared
            .iter()
            .find(|row| row.scope.worker_id.as_deref() == Some("worker-a"))
            .unwrap();
        let worker_b = shared
            .iter()
            .find(|row| row.scope.worker_id.as_deref() == Some("worker-b"))
            .unwrap();
        assert_ne!(worker_a.id, worker_b.id);
        let link_a = projection
            .link_for_row(&worker_a.id)
            .expect("worker-a link");
        let link_b = projection
            .link_for_row(&worker_b.id)
            .expect("worker-b link");
        assert_eq!(
            link_a
                .request()
                .map(|request| request.key.event_id.as_str()),
            Some("request-a")
        );
        assert_eq!(
            link_b
                .request()
                .map(|request| request.key.event_id.as_str()),
            Some("request-b")
        );
        assert_eq!(link_a.later_checks().len(), 1);
        assert_eq!(link_a.later_checks()[0].check.key.event_id, "check-a");
        assert_eq!(link_b.later_checks().len(), 1);
        assert_eq!(link_b.later_checks()[0].check.key.event_id, "check-b");
        let return_a = link_a.return_position();
        let return_b = link_b.return_position();
        assert_eq!(return_a.selected_path.as_deref(), Some("src/shared.rs"));
        assert_eq!(return_b.selected_path.as_deref(), Some("src/shared.rs"));
        assert_eq!(
            return_a
                .request
                .as_ref()
                .map(|key| (key.worker.as_deref(), key.event_id.as_str())),
            Some((Some("worker-a"), "request-a"))
        );
        assert_eq!(
            return_b
                .request
                .as_ref()
                .map(|key| (key.worker.as_deref(), key.event_id.as_str())),
            Some((Some("worker-b"), "request-b"))
        );
        assert_eq!(return_a.change.event_id, "edit-a");
        assert_eq!(return_b.change.event_id, "edit-b");
        assert_ne!(return_a.request, return_b.request);
        assert_ne!(return_a.change, return_b.change);
    }

    #[test]
    fn links_projection_never_invents_a_check_without_recorded_evidence() {
        use crate::session_evidence::changes::projection::ChangeProjection;

        let rows = [
            observation(
                "request-a",
                Some("worker-a"),
                "turn-a",
                10,
                ObservationKind::Message {
                    role: "user".into(),
                },
            ),
            observation(
                "edit-a",
                Some("worker-a"),
                "turn-a",
                20,
                ObservationKind::FileEdit(agenturm_kernel::FileEdit {
                    updated: 1,
                    ..Default::default()
                }),
            ),
            observation(
                "check-unknown",
                Some("worker-a"),
                "turn-a",
                30,
                ObservationKind::Check {
                    category: "test".into(),
                    result: "unknown".into(),
                },
            ),
            observation(
                "check-empty-category",
                Some("worker-a"),
                "turn-a",
                31,
                ObservationKind::Check {
                    category: String::new(),
                    result: "passed".into(),
                },
            ),
            observation(
                "check-equal-time",
                Some("worker-a"),
                "turn-a",
                20,
                ObservationKind::Check {
                    category: "test".into(),
                    result: "passed".into(),
                },
            ),
            observation(
                "check-too-early",
                Some("worker-a"),
                "turn-a",
                15,
                ObservationKind::Check {
                    category: "test".into(),
                    result: "passed".into(),
                },
            ),
            observation(
                "check-other-worker",
                Some("worker-b"),
                "turn-a",
                32,
                ObservationKind::Check {
                    category: "test".into(),
                    result: "passed".into(),
                },
            ),
            observation(
                "check-other-turn",
                Some("worker-a"),
                "turn-b",
                33,
                ObservationKind::Check {
                    category: "test".into(),
                    result: "passed".into(),
                },
            ),
        ];
        let refs: Vec<&Observation> = rows.iter().collect();
        let projection = ChangeProjection::from_observations(&refs, None);
        let row = projection
            .rows
            .iter()
            .find(|row| {
                row.attempts
                    .iter()
                    .any(|fact| fact.identity.event_id() == Some("edit-a"))
            })
            .unwrap();
        let link = projection.link_for_row(&row.id).unwrap();
        assert!(link.later_checks().is_empty());
        let details = link.detail_rows();
        assert!(details.iter().all(|detail| detail.label != "Later check"));
        assert!(
            details
                .iter()
                .any(|detail| detail.label == "Request"
                    && detail.value == "User request in this turn")
        );
        assert!(
            details
                .iter()
                .any(|detail| detail.label == "Return position"
                    && detail.value == "Originating user request")
        );
        let references = link.reference_rows();
        assert!(references.iter().all(|row| !row.label.starts_with("Check")));

        // A change without any recorded request still returns to the exact
        // change identity and omits the absent Request detail.
        let timeless_rows = [observation(
            "edit-timeless",
            Some("worker-a"),
            "turn-a",
            0,
            ObservationKind::FileEdit(agenturm_kernel::FileEdit {
                updated: 1,
                ..Default::default()
            }),
        )];
        let timeless_refs: Vec<&Observation> = timeless_rows.iter().collect();
        let timeless = ChangeProjection::from_observations(&timeless_refs, None);
        let timeless_row = &timeless.rows[0];
        let timeless_link = timeless.link_for_row(&timeless_row.id).unwrap();
        assert!(timeless_link.request().is_none());
        assert!(timeless_link.later_checks().is_empty());
        let timeless_details = timeless_link.detail_rows();
        assert!(
            timeless_details
                .iter()
                .all(|detail| detail.label != "Request")
        );
        assert!(
            timeless_details.iter().any(
                |detail| detail.label == "Return position" && detail.value == "Selected change"
            )
        );
        let return_refs = timeless_link.reference_rows();
        assert!(
            return_refs
                .iter()
                .any(|row| { row.label == "Return change" && row.value.contains("edit-timeless") })
        );
        assert_eq!(
            timeless_link.return_position().change.event_id,
            "edit-timeless"
        );
    }
}
