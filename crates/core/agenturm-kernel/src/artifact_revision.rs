//! Provider-neutral artifact/revision observation adapter and capability.
//!
//! This module turns explicitly admitted artifact revision observations into
//! the frozen [`crate::evidence_contracts`] vocabulary. It never infers a
//! revision from scope, event order, wall-clock time or the current worktree:
//! an exact link exists only when a producer explicitly declares the target
//! fact identity and the artifact revision is recorded with a known token.
//!
//! The capability only reports counts over the supplied observation slice. It
//! does not read Git, files, storage or native provider history.

use crate::evidence_contracts::{
    ArtifactKind, ArtifactLinkEvidence, ArtifactRevision as EvidenceArtifactRevision,
    ArtifactRevisionOrigin as EvidenceOrigin, ArtifactRevisionToken, EVIDENCE_CONTRACT_VERSION,
    EvidenceBasis,
};
use crate::work_summary::{FactRef, SummaryValue};
use crate::{Capability, MetricRow, Observation, ObservationKind, ObservationScope, ReadSnapshot};
use std::collections::BTreeMap;

pub use agenturm_protocol::observation::ArtifactRevisionOrigin as ObservationArtifactRevisionOrigin;
pub use agenturm_protocol::observation::{
    ArtifactRevisionLink, ArtifactRevisionObservation, ArtifactRevisionValue,
};

fn evidence_origin(origin: ObservationArtifactRevisionOrigin) -> EvidenceOrigin {
    match origin {
        ObservationArtifactRevisionOrigin::ProducerDeclared => EvidenceOrigin::ProducerDeclared,
        ObservationArtifactRevisionOrigin::AuthorizedWorkspaceCapture => {
            EvidenceOrigin::AuthorizedWorkspaceCapture
        }
        ObservationArtifactRevisionOrigin::Unknown => EvidenceOrigin::Unknown,
        ObservationArtifactRevisionOrigin::Withheld => EvidenceOrigin::Withheld,
    }
}

fn evidence_revision(value: &ArtifactRevisionValue) -> Option<SummaryValue<ArtifactRevisionToken>> {
    Some(match value {
        ArtifactRevisionValue::Known(token) => {
            SummaryValue::Known(ArtifactRevisionToken::parse(token.clone()).ok()?)
        }
        ArtifactRevisionValue::Partial(token) => {
            SummaryValue::Partial(ArtifactRevisionToken::parse(token.clone()).ok()?)
        }
        ArtifactRevisionValue::Absent => SummaryValue::Absent,
        ArtifactRevisionValue::Unknown => SummaryValue::Unknown,
        ArtifactRevisionValue::Withheld => SummaryValue::Withheld,
        ArtifactRevisionValue::NotApplicable => SummaryValue::NotApplicable,
    })
}

/// Convert one admitted artifact revision observation into the shared
/// evidence contract. Invalid, non-artifact or source-scoped rows yield `None`.
pub fn admitted_artifact_revision(
    row: &Observation,
    snapshot_id: Option<ReadSnapshot>,
) -> Option<EvidenceArtifactRevision> {
    let ObservationKind::ArtifactRevision(payload) = &row.kind else {
        return None;
    };
    if row.identity.scope != ObservationScope::Session
        || row.identity.session_id.as_deref().is_none_or(str::is_empty)
        || !payload.is_valid()
    {
        return None;
    }
    let artifact_kind = ArtifactKind::parse(payload.artifact_kind.clone()).ok()?;
    let revision = evidence_revision(&payload.revision)?;
    Some(EvidenceArtifactRevision {
        artifact_kind,
        revision,
        origin: evidence_origin(payload.origin),
        fact: FactRef::from_observation(row, snapshot_id),
    })
}

/// Bounded projection of artifact revision observations and explicitly
/// producer-linked facts. `links` contains only exact fact identities that
/// resolve to an admitted row in the supplied slice.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ArtifactRevisionProjection {
    pub artifact_revisions: Vec<EvidenceArtifactRevision>,
    pub links: Vec<ArtifactLinkEvidence>,
    pub unresolved_links: usize,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct FactKey {
    source_id: String,
    session_id: Option<String>,
    worker_id: Option<String>,
    turn_id: Option<String>,
    operation_id: Option<String>,
    event_id: String,
    revision: u32,
}

impl FactKey {
    fn from_row(row: &Observation) -> Self {
        Self {
            source_id: row.harness_id.as_str().to_owned(),
            session_id: row.identity.session_id.clone(),
            worker_id: row.identity.worker_id.clone(),
            turn_id: row.identity.turn_id.clone(),
            operation_id: row.identity.operation_id.clone(),
            event_id: row.event_id.clone(),
            revision: row.revision,
        }
    }

    fn linked(row: &Observation, link: &ArtifactRevisionLink) -> Self {
        Self {
            source_id: row.harness_id.as_str().to_owned(),
            session_id: row.identity.session_id.clone(),
            worker_id: row.identity.worker_id.clone(),
            turn_id: row.identity.turn_id.clone(),
            operation_id: link
                .operation_id
                .clone()
                .or_else(|| row.identity.operation_id.clone()),
            event_id: link.event_id.clone(),
            revision: link.revision,
        }
    }
}

fn latest_rows<'a>(rows: &[&'a Observation]) -> Vec<&'a Observation> {
    let mut latest: BTreeMap<(&str, &str), &'a Observation> = BTreeMap::new();
    for &row in rows {
        let key = (row.harness_id.as_str(), row.event_id.as_str());
        let current = latest.entry(key).or_insert(row);
        if row.revision > current.revision {
            *current = row;
        }
    }
    let mut latest: Vec<&'a Observation> = latest.into_values().collect();
    latest.sort_unstable_by_key(|row| {
        (
            row.observed_at_unix_ns,
            row.harness_id.as_str(),
            row.event_id.as_str(),
            row.revision,
        )
    });
    latest
}

/// Project explicit artifact revisions and producer-declared links from the
/// supplied admitted observations. Corrections use the newest revision of each
/// source event; duplicate input rows are idempotent.
pub fn project_artifact_revisions(
    rows: &[Observation],
    snapshot_id: Option<ReadSnapshot>,
) -> ArtifactRevisionProjection {
    let row_refs: Vec<&Observation> = rows.iter().collect();
    let mut targets: BTreeMap<FactKey, &Observation> = BTreeMap::new();
    for row in &row_refs {
        targets.entry(FactKey::from_row(row)).or_insert(*row);
    }

    let mut projection = ArtifactRevisionProjection::default();
    for row in latest_rows(&row_refs) {
        let ObservationKind::ArtifactRevision(payload) = &row.kind else {
            continue;
        };
        let Some(artifact) = admitted_artifact_revision(row, snapshot_id) else {
            continue;
        };
        projection.artifact_revisions.push(artifact.clone());
        let Some(link) = &payload.linked_fact else {
            continue;
        };
        let Some(target) = targets.get(&FactKey::linked(row, link)) else {
            projection.unresolved_links += 1;
            continue;
        };
        let basis = match payload.origin {
            ObservationArtifactRevisionOrigin::ProducerDeclared
            | ObservationArtifactRevisionOrigin::AuthorizedWorkspaceCapture => {
                EvidenceBasis::Recorded
            }
            ObservationArtifactRevisionOrigin::Unknown => EvidenceBasis::Unknown,
            ObservationArtifactRevisionOrigin::Withheld => EvidenceBasis::Withheld,
        };
        projection.links.push(ArtifactLinkEvidence {
            basis,
            fact: FactRef::from_observation(target, snapshot_id),
            artifact: SummaryValue::Known(artifact),
        });
    }
    projection
}

/// A provider-neutral capability that reports bounded artifact revision and
/// link counts over the observations supplied by the kernel.
pub struct ArtifactRevisionCapability;

impl Capability for ArtifactRevisionCapability {
    fn evaluate(&self, observations: &[Observation]) -> Result<Vec<MetricRow>, String> {
        let projection = project_artifact_revisions(observations, None);
        let exact = projection
            .links
            .iter()
            .filter(|link| link.exact_recorded_artifact().is_some())
            .count();
        let non_exact = projection.links.len().saturating_sub(exact);
        Ok(vec![
            MetricRow {
                label: "Contract version".into(),
                value: EVIDENCE_CONTRACT_VERSION.to_string(),
            },
            MetricRow {
                label: "Artifact revisions".into(),
                value: projection.artifact_revisions.len().to_string(),
            },
            MetricRow {
                label: "Exact recorded links".into(),
                value: exact.to_string(),
            },
            MetricRow {
                label: "Non-exact links".into(),
                value: non_exact.to_string(),
            },
            MetricRow {
                label: "Unresolved links".into(),
                value: projection.unresolved_links.to_string(),
            },
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evidence_contracts::ArtifactRevisionOrigin as EvidenceArtifactOrigin;
    use crate::{ExtensionId, ObservationIdentity};
    use agenturm_protocol::observation::{
        ArtifactRevisionLink, ArtifactRevisionObservation, ArtifactRevisionOrigin,
        ArtifactRevisionValue,
    };

    fn token(byte: char) -> String {
        format!("sha256:{}", byte.to_string().repeat(64))
    }

    fn observation(event_id: &str, kind: ObservationKind, observed_at_unix_ns: u64) -> Observation {
        Observation {
            harness_id: ExtensionId::parse("harness.zeta-artifact").unwrap(),
            event_id: event_id.into(),
            revision: 0,
            identity: ObservationIdentity {
                scope: ObservationScope::Session,
                session_id: Some("session-shared".into()),
                worker_id: Some("worker-alpha".into()),
                turn_id: Some("turn-shared".into()),
                operation_id: None,
            },
            observed_at_unix_ns,
            kind,
        }
    }

    fn check(event_id: &str, observed_at_unix_ns: u64) -> Observation {
        let mut row = observation(
            event_id,
            ObservationKind::Check {
                category: "test".into(),
                result: "passed".into(),
            },
            observed_at_unix_ns,
        );
        row.identity.operation_id = Some("op-check-a".into());
        row
    }

    fn artifact(
        event_id: &str,
        revision: ArtifactRevisionValue,
        origin: ArtifactRevisionOrigin,
        linked_fact: Option<ArtifactRevisionLink>,
        observed_at_unix_ns: u64,
    ) -> Observation {
        observation(
            event_id,
            ObservationKind::ArtifactRevision(ArtifactRevisionObservation {
                artifact_kind: "workspace".into(),
                revision,
                origin,
                linked_fact,
            }),
            observed_at_unix_ns,
        )
    }

    fn link_to(event_id: &str) -> Option<ArtifactRevisionLink> {
        Some(ArtifactRevisionLink {
            event_id: event_id.into(),
            revision: 0,
            operation_id: Some("op-check-a".into()),
        })
    }

    #[test]
    fn producer_declared_same_revision_link_is_exact() {
        let rows = vec![
            check("check-pass-a", 200),
            artifact(
                "artifact-rev-a",
                ArtifactRevisionValue::Known(token('a')),
                ArtifactRevisionOrigin::ProducerDeclared,
                link_to("check-pass-a"),
                100,
            ),
        ];
        let projection = project_artifact_revisions(&rows, Some(ReadSnapshot::from(7)));
        assert_eq!(projection.artifact_revisions.len(), 1);
        assert_eq!(projection.links.len(), 1);
        assert_eq!(projection.unresolved_links, 0);
        let artifact = &projection.artifact_revisions[0];
        assert_eq!(artifact.origin, EvidenceArtifactOrigin::ProducerDeclared);
        assert_eq!(artifact.artifact_kind.as_str(), "workspace");
        assert_eq!(artifact.known_revision().unwrap().as_str(), token('a'));
        let link = &projection.links[0];
        assert_eq!(link.basis, EvidenceBasis::Recorded);
        assert_eq!(link.fact.event_id, "check-pass-a");
        assert_eq!(link.fact.operation_id.as_deref(), Some("op-check-a"));
        assert_eq!(link.fact.snapshot_id, Some(ReadSnapshot::from(7)));
        assert_eq!(link.scope(), artifact.scope());
        let exact = link.exact_recorded_artifact().unwrap();
        assert_eq!(exact, artifact);
        assert!(exact.same_revision(artifact));

        // Negative control: a different token or artifact kind is not the same
        // revision even when the fact link and artifact kind match.
        let mut other = artifact.clone();
        other.revision = SummaryValue::Known(ArtifactRevisionToken::parse(token('b')).unwrap());
        assert!(!artifact.same_revision(&other));
        let mut other_kind = artifact.clone();
        other_kind.artifact_kind = ArtifactKind::parse("git_commit").unwrap();
        assert!(!artifact.same_revision(&other_kind));
    }

    #[test]
    fn unknown_and_withheld_origin_links_are_never_exact() {
        let rows = vec![
            check("check-pass-a", 200),
            artifact(
                "artifact-unknown-origin",
                ArtifactRevisionValue::Known(token('a')),
                ArtifactRevisionOrigin::Unknown,
                link_to("check-pass-a"),
                100,
            ),
            artifact(
                "artifact-withheld-origin",
                ArtifactRevisionValue::Known(token('b')),
                ArtifactRevisionOrigin::Withheld,
                link_to("check-pass-a"),
                101,
            ),
            artifact(
                "artifact-missing",
                ArtifactRevisionValue::Unknown,
                ArtifactRevisionOrigin::ProducerDeclared,
                link_to("check-pass-a"),
                102,
            ),
            artifact(
                "artifact-partial",
                ArtifactRevisionValue::Partial(token('c')),
                ArtifactRevisionOrigin::ProducerDeclared,
                link_to("check-pass-a"),
                103,
            ),
        ];
        let projection = project_artifact_revisions(&rows, None);
        assert_eq!(projection.artifact_revisions.len(), 4);
        assert_eq!(projection.links.len(), 4);
        let by_event = |event_id: &str| {
            projection
                .links
                .iter()
                .find(|link| {
                    matches!(&link.artifact, SummaryValue::Known(artifact) if artifact.fact.event_id == event_id)
                })
                .unwrap()
        };
        assert_eq!(
            by_event("artifact-unknown-origin").basis,
            EvidenceBasis::Unknown
        );
        assert_eq!(
            by_event("artifact-withheld-origin").basis,
            EvidenceBasis::Withheld
        );
        for event_id in [
            "artifact-unknown-origin",
            "artifact-withheld-origin",
            "artifact-missing",
            "artifact-partial",
        ] {
            assert_eq!(
                by_event(event_id).exact_recorded_artifact(),
                None,
                "{event_id} must never become exact"
            );
        }
        let unknown_artifact = &projection.artifact_revisions[0];
        assert_eq!(unknown_artifact.origin, EvidenceArtifactOrigin::Unknown);
        let withheld_artifact = &projection.artifact_revisions[1];
        assert_eq!(withheld_artifact.origin, EvidenceArtifactOrigin::Withheld);
        assert_eq!(
            projection.artifact_revisions[2].revision,
            SummaryValue::Unknown
        );
        assert_eq!(
            projection.artifact_revisions[3].revision,
            SummaryValue::Partial(ArtifactRevisionToken::parse(token('c')).unwrap())
        );
    }

    #[test]
    fn unresolved_or_wrong_scope_links_are_not_invented() {
        let mut wrong_scope = artifact(
            "artifact-wrong-scope",
            ArtifactRevisionValue::Known(token('a')),
            ArtifactRevisionOrigin::ProducerDeclared,
            link_to("check-pass-a"),
            100,
        );
        wrong_scope.identity.worker_id = Some("worker-beta".into());
        let rows = vec![
            check("check-pass-a", 200),
            artifact(
                "artifact-missing-target",
                ArtifactRevisionValue::Known(token('b')),
                ArtifactRevisionOrigin::ProducerDeclared,
                link_to("missing-check"),
                100,
            ),
            wrong_scope,
            artifact(
                "artifact-standalone",
                ArtifactRevisionValue::Known(token('c')),
                ArtifactRevisionOrigin::ProducerDeclared,
                None,
                101,
            ),
        ];
        let projection = project_artifact_revisions(&rows, None);
        assert_eq!(projection.artifact_revisions.len(), 3);
        assert!(projection.links.is_empty());
        assert_eq!(projection.unresolved_links, 2);
    }

    #[test]
    fn current_workspace_checkout_does_not_retroactively_validate_old_check() {
        let check = check("check-old", 200);
        let captured = artifact(
            "workspace-capture-current",
            ArtifactRevisionValue::Known(token('b')),
            ArtifactRevisionOrigin::AuthorizedWorkspaceCapture,
            None,
            900,
        );
        let rows = vec![check.clone(), captured];
        let projection = project_artifact_revisions(&rows, None);
        assert_eq!(projection.artifact_revisions.len(), 1);
        assert_eq!(
            projection.artifact_revisions[0].origin,
            EvidenceArtifactOrigin::AuthorizedWorkspaceCapture
        );
        assert!(
            projection.links.is_empty(),
            "a current checkout observation cannot attach itself to an old check"
        );
        assert_eq!(projection.unresolved_links, 0);

        // Even an earlier explicit producer link stays on its recorded token
        // and is never rewritten to the later checkout token.
        let linked_old = artifact(
            "artifact-old",
            ArtifactRevisionValue::Known(token('a')),
            ArtifactRevisionOrigin::ProducerDeclared,
            link_to("check-old"),
            100,
        );
        let mut later_checkout = artifact(
            "workspace-capture-later",
            ArtifactRevisionValue::Known(token('b')),
            ArtifactRevisionOrigin::AuthorizedWorkspaceCapture,
            None,
            950,
        );
        later_checkout.identity.operation_id = Some("op-check-a".into());
        let projection = project_artifact_revisions(&[check, linked_old, later_checkout], None);
        assert_eq!(projection.links.len(), 1);
        let exact = projection.links[0].exact_recorded_artifact().unwrap();
        assert_eq!(exact.known_revision().unwrap().as_str(), token('a'));
        let checkout_revision = &projection.artifact_revisions[1];
        assert!(!exact.same_revision(checkout_revision));
    }

    #[test]
    fn corrections_replace_artifact_revision_projection_idempotently() {
        let mut correction = artifact(
            "artifact-rev-a",
            ArtifactRevisionValue::Known(token('b')),
            ArtifactRevisionOrigin::ProducerDeclared,
            link_to("check-pass-a"),
            101,
        );
        correction.revision = 1;
        let rows = vec![
            check("check-pass-a", 200),
            artifact(
                "artifact-rev-a",
                ArtifactRevisionValue::Known(token('a')),
                ArtifactRevisionOrigin::ProducerDeclared,
                link_to("check-pass-a"),
                100,
            ),
            correction,
        ];
        let first = project_artifact_revisions(&rows, None);
        assert_eq!(first.artifact_revisions.len(), 1);
        assert_eq!(first.links.len(), 1);
        assert_eq!(
            first.artifact_revisions[0]
                .known_revision()
                .unwrap()
                .as_str(),
            token('b')
        );
        let repeat = project_artifact_revisions(&rows, None);
        assert_eq!(first, repeat);

        let capability = ArtifactRevisionCapability
            .evaluate(&rows)
            .expect("capability evaluates");
        let value = |label: &str| {
            capability
                .iter()
                .find(|row| row.label == label)
                .map(|row| row.value.as_str())
                .unwrap()
        };
        assert_eq!(value("Artifact revisions"), "1");
        assert_eq!(value("Exact recorded links"), "1");
        assert_eq!(value("Non-exact links"), "0");
        assert_eq!(value("Unresolved links"), "0");
    }

    #[test]
    fn admission_requires_exact_session_identity_and_bounded_metadata() {
        use crate::{Harness, Kernel, RawObservation};

        struct FixedHarness(Vec<RawObservation>);
        impl Harness for FixedHarness {
            fn poll(&mut self) -> Result<Vec<RawObservation>, String> {
                Ok(self.0.clone())
            }
        }
        let valid = artifact(
            "artifact-rev-a",
            ArtifactRevisionValue::Known(token('a')),
            ArtifactRevisionOrigin::ProducerDeclared,
            Some(ArtifactRevisionLink {
                event_id: "check-pass-a".into(),
                revision: 0,
                operation_id: None,
            }),
            100,
        );
        let raw = |row: &Observation| RawObservation {
            event_id: row.event_id.clone(),
            revision: row.revision,
            identity: row.identity.clone(),
            observed_at_unix_ns: row.observed_at_unix_ns,
            kind: row.kind.clone(),
        };
        let mut kernel = Kernel::new();
        kernel
            .register_harness(
                ExtensionId::parse("harness.zeta-artifact").unwrap(),
                FixedHarness(vec![raw(&valid)]),
            )
            .unwrap();
        let snapshot = kernel.refresh();
        assert!(snapshot.failures.is_empty(), "{:?}", snapshot.failures);
        assert_eq!(snapshot.observations.len(), 1);

        for invalid in [
            {
                let mut row = valid.clone();
                row.identity = ObservationIdentity::source();
                row
            },
            {
                let mut row = valid.clone();
                let ObservationKind::ArtifactRevision(payload) = &mut row.kind else {
                    unreachable!()
                };
                payload.artifact_kind = "../private".into();
                row
            },
            {
                let mut row = valid.clone();
                let ObservationKind::ArtifactRevision(payload) = &mut row.kind else {
                    unreachable!()
                };
                payload.linked_fact = Some(ArtifactRevisionLink {
                    event_id: "../private".into(),
                    revision: 0,
                    operation_id: None,
                });
                row
            },
        ] {
            let mut kernel = Kernel::new();
            kernel
                .register_harness(
                    ExtensionId::parse("harness.zeta-artifact").unwrap(),
                    FixedHarness(vec![raw(&invalid)]),
                )
                .unwrap();
            let snapshot = kernel.refresh();
            assert!(snapshot.observations.is_empty());
            assert_eq!(snapshot.failures.len(), 1);
            assert!(!snapshot.failures[0].message.contains("private"));
        }
    }
}
