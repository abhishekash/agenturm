//! Artifact-aware review receipt presentation over the ER-08 reducer.
//!
//! The formatter is presentation-only: it calls the shared revision-aware
//! verification reducer over already admitted metadata observations and then
//! renders the retained verdict, artifact links, coverage, remaining
//! unverified work and a safe human next action. It never reads Git, files,
//! provider-native transcripts or live process state, and it never asserts a
//! current-checkout or release result.
//!
//! The same formatter feeds the receipt (HTML/Markdown/JSON/text) and the
//! exact-turn review projection so both present the same verdict vocabulary:
//! `passed_for_recorded_revision`, `passed_before_later_change`,
//! `failed_for_recorded_revision`, `no_applicable_check_recorded` and
//! `revision_or_coverage_unknown`.

use agenturm_kernel::evidence_contracts::{ArtifactRevision, ArtifactRevisionOrigin};
use agenturm_kernel::revision_verification::{
    CheckRevisionVerdict, CompletionContradiction, CompletionContradictionKind,
    RevisionCheckAssessment, RevisionEvidenceGap, RevisionLinkState, RevisionVerdict,
    RevisionVerificationReduction, ScopedRevisionVerification, reduce_revision_verification,
};
use agenturm_kernel::verification_outcome::OutcomeScopeKey;
use agenturm_kernel::work_summary::{CheckResult, CoverageState, FactRef, SummaryValue};
use agenturm_kernel::{
    ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationScope, ReadSnapshot,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const CHECKOUT_LIMITATION: &str = "The present checkout is not verified by this receipt; retained evidence is not independent attestation or release certification.";
const UNRECORDED_WORK_LIMITATION: &str =
    "Unrecorded work outside the retained evidence remains unknown.";

#[derive(Clone, Copy, Debug)]
pub(crate) struct ScopeFilter<'a> {
    pub source_id: &'a str,
    pub session_id: &'a str,
    pub worker_id: Option<&'a str>,
    pub turn_id: Option<&'a str>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ScopeIdentity {
    pub source_id: String,
    pub session_id: String,
    pub worker_id: Option<String>,
    pub turn_id: Option<String>,
}

impl ScopeIdentity {
    fn from_scope_key(scope: &OutcomeScopeKey) -> Self {
        Self {
            source_id: clean_text(scope.source_id.as_str()),
            session_id: clean_text(&scope.session_id),
            worker_id: scope.worker_id.as_deref().map(clean_text),
            turn_id: scope.turn_id.as_deref().map(clean_text),
        }
    }

    fn from_filter(filter: &ScopeFilter<'_>, worker: Option<String>, turn: Option<String>) -> Self {
        Self {
            source_id: clean_text(filter.source_id),
            session_id: clean_text(filter.session_id),
            worker_id: worker.map(|value| clean_text(&value)),
            turn_id: turn.map(|value| clean_text(&value)),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "source_id": self.source_id,
            "session_id": self.session_id,
            "worker_id": self.worker_id,
            "turn_id": self.turn_id,
        })
    }

    fn display(&self) -> String {
        format!(
            "source {} · session {} · worker {} · turn {}",
            json!(self.source_id),
            json!(self.session_id),
            option_text(self.worker_id.as_deref()),
            option_text(self.turn_id.as_deref())
        )
    }
}

fn option_text(value: Option<&str>) -> String {
    value.map_or_else(|| "not set".into(), |value| json!(value).to_string())
}

fn clean_text(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect()
}

fn clean_optional(value: Option<&str>) -> Option<String> {
    value.filter(|part| !part.is_empty()).map(str::to_owned)
}

fn bool_word(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FactPresentation {
    pub event_id: String,
    pub revision: u32,
    pub operation_id: Option<String>,
    pub worker_id: Option<String>,
    pub turn_id: Option<String>,
}

impl FactPresentation {
    fn from_fact(fact: &FactRef) -> Self {
        Self {
            event_id: clean_text(&fact.event_id),
            revision: fact.revision,
            operation_id: fact.operation_id.as_deref().map(clean_text),
            worker_id: fact.worker_id.as_deref().map(clean_text),
            turn_id: fact.turn_id.as_deref().map(clean_text),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "event_id": self.event_id,
            "revision": self.revision,
            "operation_id": self.operation_id,
            "worker_id": self.worker_id,
            "turn_id": self.turn_id,
        })
    }

    fn display(&self) -> String {
        let mut text = format!("event {} revision {}", self.event_id, self.revision);
        if let Some(operation) = &self.operation_id {
            text.push_str(&format!(" operation {operation}"));
        }
        if let Some(worker) = &self.worker_id {
            text.push_str(&format!(" worker {worker}"));
        }
        if let Some(turn) = &self.turn_id {
            text.push_str(&format!(" turn {turn}"));
        }
        text
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ArtifactPresentation {
    pub artifact_kind: String,
    pub revision_state: &'static str,
    pub revision: Option<String>,
    pub origin: &'static str,
    pub fact: FactPresentation,
}

impl ArtifactPresentation {
    fn from_artifact(artifact: &ArtifactRevision) -> Self {
        let (revision_state, revision) = match &artifact.revision {
            SummaryValue::Known(token) => ("known", Some(token.as_str().to_owned())),
            SummaryValue::Partial(token) => ("partial", Some(token.as_str().to_owned())),
            SummaryValue::Absent => ("absent", None),
            SummaryValue::Unknown => ("unknown", None),
            SummaryValue::Withheld => ("withheld", None),
            SummaryValue::NotApplicable => ("not_applicable", None),
        };
        Self {
            artifact_kind: clean_text(artifact.artifact_kind.as_str()),
            revision_state,
            revision,
            origin: origin_label(artifact.origin),
            fact: FactPresentation::from_fact(&artifact.fact),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "artifact_kind": self.artifact_kind,
            "revision_state": self.revision_state,
            "revision": self.revision,
            "origin": self.origin,
            "fact": self.fact.to_json(),
        })
    }

    fn display(&self) -> String {
        let revision = match (&self.revision, self.revision_state) {
            (Some(token), "known") => token.clone(),
            (Some(token), state) => format!("{token} ({state})"),
            (None, state) => format!("<{state}>"),
        };
        format!(
            "{} @ {} · origin {} · {}",
            self.artifact_kind,
            revision,
            self.origin,
            self.fact.display()
        )
    }
}

fn origin_label(origin: ArtifactRevisionOrigin) -> &'static str {
    match origin {
        ArtifactRevisionOrigin::ProducerDeclared => "producer_declared",
        ArtifactRevisionOrigin::AuthorizedWorkspaceCapture => "authorized_workspace_capture",
        ArtifactRevisionOrigin::Unknown => "unknown",
        ArtifactRevisionOrigin::Withheld => "withheld",
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CheckLinkPresentation {
    pub category: String,
    pub result: &'static str,
    pub fact: FactPresentation,
    pub stale: bool,
    pub ordering_unknown: bool,
    pub link_state: &'static str,
    pub linked_artifact: Option<ArtifactPresentation>,
    pub matches_selected_artifact: bool,
    pub verdict: &'static str,
    pub changes_after: Vec<FactPresentation>,
}

impl CheckLinkPresentation {
    fn from_assessment(assessment: &RevisionCheckAssessment) -> Self {
        Self {
            category: clean_text(&assessment.key.check),
            result: check_result_label(assessment.result),
            fact: FactPresentation::from_fact(&assessment.fact),
            stale: assessment.stale,
            ordering_unknown: assessment.ordering_unknown,
            link_state: link_state_label(assessment.link_state),
            linked_artifact: assessment
                .linked_artifact
                .as_ref()
                .map(ArtifactPresentation::from_artifact),
            matches_selected_artifact: assessment.matches_selected_artifact,
            verdict: check_verdict_label(assessment.verdict),
            changes_after: assessment
                .changes_after
                .iter()
                .map(FactPresentation::from_fact)
                .collect(),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "category": self.category,
            "result": self.result,
            "fact": self.fact.to_json(),
            "stale": self.stale,
            "ordering_unknown": self.ordering_unknown,
            "link_state": self.link_state,
            "linked_artifact": self.linked_artifact.as_ref().map(ArtifactPresentation::to_json),
            "matches_selected_artifact": self.matches_selected_artifact,
            "verdict": self.verdict,
            "changes_after": self.changes_after.iter().map(FactPresentation::to_json).collect::<Vec<_>>(),
        })
    }

    fn display(&self) -> String {
        let linked = self
            .linked_artifact
            .as_ref()
            .map_or_else(|| "none recorded".to_owned(), ArtifactPresentation::display);
        let mut text = format!(
            "check '{}' · {} · {} · link {} · linked artifact {} · matches selected recorded revision: {} · verdict {}",
            self.category,
            self.result,
            self.fact.display(),
            self.link_state,
            linked,
            bool_word(self.matches_selected_artifact),
            self.verdict
        );
        if self.stale {
            text.push_str(" · stale");
        }
        if self.ordering_unknown {
            text.push_str(" · order unknown");
        }
        if !self.changes_after.is_empty() {
            let changes = self
                .changes_after
                .iter()
                .map(FactPresentation::display)
                .collect::<Vec<_>>()
                .join(", ");
            text.push_str(&format!(" · changes after: {changes}"));
        }
        text
    }
}

fn check_result_label(result: CheckResult) -> &'static str {
    match result {
        CheckResult::Passed => "passed",
        CheckResult::Failed => "failed",
        CheckResult::Unknown => "unknown",
    }
}

fn link_state_label(state: RevisionLinkState) -> &'static str {
    match state {
        RevisionLinkState::Exact => "exact",
        RevisionLinkState::NonExact => "non_exact",
        RevisionLinkState::Conflicting => "conflicting",
        RevisionLinkState::Missing => "missing",
    }
}

fn check_verdict_label(verdict: CheckRevisionVerdict) -> &'static str {
    match verdict {
        CheckRevisionVerdict::PassedForRecordedRevision => "passed_for_recorded_revision",
        CheckRevisionVerdict::FailedForRecordedRevision => "failed_for_recorded_revision",
        CheckRevisionVerdict::PassedBeforeLaterChange => "passed_before_later_change",
        CheckRevisionVerdict::OtherRevision => "other_revision",
        CheckRevisionVerdict::RevisionUnknown => "revision_unknown",
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ContradictionPresentation {
    pub kind: &'static str,
    pub check_category: Option<String>,
    pub worker_scope: Option<ScopeIdentity>,
    pub facts: Vec<FactPresentation>,
    pub facts_truncated: bool,
}

impl ContradictionPresentation {
    fn from_contradiction(contradiction: &CompletionContradiction) -> Self {
        Self {
            kind: contradiction_kind_label(contradiction.kind),
            check_category: contradiction
                .check
                .as_ref()
                .map(|check| clean_text(&check.check)),
            worker_scope: contradiction
                .worker_scope
                .as_ref()
                .map(ScopeIdentity::from_scope_key),
            facts: contradiction
                .facts
                .iter()
                .map(FactPresentation::from_fact)
                .collect(),
            facts_truncated: contradiction.facts_truncated,
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "kind": self.kind,
            "check_category": self.check_category,
            "worker_scope": self.worker_scope.as_ref().map(ScopeIdentity::to_json),
            "facts": self.facts.iter().map(FactPresentation::to_json).collect::<Vec<_>>(),
            "facts_truncated": self.facts_truncated,
        })
    }
}

fn contradiction_kind_label(kind: CompletionContradictionKind) -> &'static str {
    match kind {
        CompletionContradictionKind::FailedCheck => "failed_check",
        CompletionContradictionKind::StaleCheck => "stale_check",
        CompletionContradictionKind::FailedDelegatedWorker => "failed_delegated_worker",
        CompletionContradictionKind::NoApplicableCheck => "no_applicable_check",
        CompletionContradictionKind::IntermittentAttempts => "intermittent_attempts",
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RevisionCoveragePresentation {
    pub scope_retained: bool,
    pub complete: bool,
    pub outcome_coverage: &'static str,
    pub page_truncated: bool,
    pub outcome_truncated: bool,
    pub artifacts_truncated: bool,
    pub links_truncated: bool,
    pub contradictions_truncated: bool,
    pub contradiction_facts_truncated: bool,
    pub evidence_refs_truncated: bool,
    pub reasons: Vec<&'static str>,
    pub unresolved_links: usize,
    pub unattached_artifact_revisions: usize,
    pub unattached_links: usize,
}

impl RevisionCoveragePresentation {
    fn to_json(&self) -> Value {
        json!({
            "scope_retained": self.scope_retained,
            "complete": self.complete,
            "outcome_coverage": self.outcome_coverage,
            "page_truncated": self.page_truncated,
            "outcome_truncated": self.outcome_truncated,
            "artifacts_truncated": self.artifacts_truncated,
            "links_truncated": self.links_truncated,
            "contradictions_truncated": self.contradictions_truncated,
            "contradiction_facts_truncated": self.contradiction_facts_truncated,
            "evidence_refs_truncated": self.evidence_refs_truncated,
            "reasons": self.reasons,
            "unresolved_links": self.unresolved_links,
            "unattached_artifact_revisions": self.unattached_artifact_revisions,
            "unattached_links": self.unattached_links,
        })
    }

    fn text(&self) -> String {
        format!(
            "Scope retained: {}\nComplete: {} · outcome coverage: {}\nTruncated: page={} · outcome={} · artifacts={} · links={} · contradictions={} · contradiction facts={} · evidence refs={}\nGap reasons: {}\nUnresolved artifact links: {} · unattached artifact revisions: {} · unattached links: {}",
            bool_word(self.scope_retained),
            bool_word(self.complete),
            self.outcome_coverage,
            bool_word(self.page_truncated),
            bool_word(self.outcome_truncated),
            bool_word(self.artifacts_truncated),
            bool_word(self.links_truncated),
            bool_word(self.contradictions_truncated),
            bool_word(self.contradiction_facts_truncated),
            bool_word(self.evidence_refs_truncated),
            if self.reasons.is_empty() {
                "none".to_owned()
            } else {
                self.reasons.join(", ")
            },
            self.unresolved_links,
            self.unattached_artifact_revisions,
            self.unattached_links
        )
    }
}

fn coverage_state_label(state: CoverageState) -> &'static str {
    match state {
        CoverageState::Complete => "complete",
        CoverageState::Partial => "partial",
        CoverageState::Unknown => "unknown",
        CoverageState::Withheld => "withheld",
        CoverageState::NotApplicable => "not_applicable",
    }
}

fn gap_label(gap: RevisionEvidenceGap) -> &'static str {
    match gap {
        RevisionEvidenceGap::NoRecordedCheck => "no_recorded_check",
        RevisionEvidenceGap::NoRecordedArtifactRevision => "no_recorded_artifact_revision",
        RevisionEvidenceGap::SelectedArtifactRevisionNotExact => {
            "selected_artifact_revision_not_exact"
        }
        RevisionEvidenceGap::MissingExactLink => "missing_exact_link",
        RevisionEvidenceGap::NonExactLink => "non_exact_link",
        RevisionEvidenceGap::ConflictingExactLinks => "conflicting_exact_links",
        RevisionEvidenceGap::LinkedDifferentRevision => "linked_different_revision",
        RevisionEvidenceGap::LaterChangeAfterPass => "later_change_after_pass",
        RevisionEvidenceGap::OrderingUnknown => "ordering_unknown",
        RevisionEvidenceGap::ResultUnknown => "result_unknown",
        RevisionEvidenceGap::PartialOutcomeCoverage => "partial_outcome_coverage",
        RevisionEvidenceGap::ArtifactLimitReached => "artifact_limit_reached",
        RevisionEvidenceGap::LinkLimitReached => "link_limit_reached",
        RevisionEvidenceGap::ContradictionLimitReached => "contradiction_limit_reached",
        RevisionEvidenceGap::EvidenceReferenceLimitReached => "evidence_reference_limit_reached",
    }
}

fn gap_remaining_text(gap: RevisionEvidenceGap) -> &'static str {
    match gap {
        RevisionEvidenceGap::NoRecordedCheck => {
            "No recorded check is present in the retained evidence."
        }
        RevisionEvidenceGap::NoRecordedArtifactRevision => {
            "No recorded artifact revision is retained for this scope."
        }
        RevisionEvidenceGap::SelectedArtifactRevisionNotExact => {
            "The selected artifact revision is not an exact recorded revision token."
        }
        RevisionEvidenceGap::MissingExactLink => {
            "A recorded check has no explicit link to a recorded artifact revision."
        }
        RevisionEvidenceGap::NonExactLink => {
            "An artifact link is inferred, unknown, withheld or otherwise not recorded."
        }
        RevisionEvidenceGap::ConflictingExactLinks => {
            "Conflicting exact artifact revisions are linked to the same recorded check."
        }
        RevisionEvidenceGap::LinkedDifferentRevision => {
            "A linked artifact revision differs from the selected recorded revision."
        }
        RevisionEvidenceGap::LaterChangeAfterPass => {
            "A recorded change occurred after a passing check."
        }
        RevisionEvidenceGap::OrderingUnknown => {
            "Recorded times do not establish check and change order."
        }
        RevisionEvidenceGap::ResultUnknown => "A recorded check result is unknown.",
        RevisionEvidenceGap::PartialOutcomeCoverage => {
            "Outcome or page coverage is partial; absence of evidence is not established."
        }
        RevisionEvidenceGap::ArtifactLimitReached => {
            "Artifact revision evidence reached its retained bound."
        }
        RevisionEvidenceGap::LinkLimitReached => {
            "Artifact link evidence reached its retained bound."
        }
        RevisionEvidenceGap::ContradictionLimitReached => {
            "Completion contradiction evidence reached its retained bound."
        }
        RevisionEvidenceGap::EvidenceReferenceLimitReached => {
            "Evidence reference list reached its retained bound."
        }
    }
}

#[derive(Clone, Debug)]
enum SequenceDetail {
    Check {
        category: String,
        result: &'static str,
    },
    FileEdit {
        added: u16,
        updated: u16,
        deleted: u16,
        moved: u16,
    },
    FileChange {
        files: u16,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct RecordedSequenceEntry {
    pub kind: &'static str,
    pub event_id: String,
    pub revision: u32,
    pub observed_at_unix_ns: u64,
    pub summary: String,
    detail: SequenceDetail,
}

impl RecordedSequenceEntry {
    fn to_json(&self) -> Value {
        let mut value = json!({
            "kind": self.kind,
            "event_id": self.event_id,
            "revision": self.revision,
            "observed_at_unix_ns": self.observed_at_unix_ns,
            "summary": self.summary,
        });
        match &self.detail {
            SequenceDetail::Check { category, result } => {
                value["category"] = json!(category);
                value["result"] = json!(result);
            }
            SequenceDetail::FileEdit {
                added,
                updated,
                deleted,
                moved,
            } => {
                value["added"] = json!(added);
                value["updated"] = json!(updated);
                value["deleted"] = json!(deleted);
                value["moved"] = json!(moved);
            }
            SequenceDetail::FileChange { files } => {
                value["files"] = json!(files);
                value["write_unverified"] = json!(true);
            }
        }
        value
    }

    fn display(&self) -> String {
        format!(
            "{} · event {} revision {} · observed_at_unix_ns {}",
            self.summary, self.event_id, self.revision, self.observed_at_unix_ns
        )
    }
}

#[derive(Clone, Debug)]
pub(crate) struct RevisionScopePresentation {
    pub scope: ScopeIdentity,
    pub verdict: &'static str,
    pub verdict_meaning: &'static str,
    pub next_human_action: &'static str,
    pub selected_artifact: Option<ArtifactPresentation>,
    pub artifact_links: Vec<CheckLinkPresentation>,
    pub contradictions: Vec<ContradictionPresentation>,
    pub remaining_unverified: Vec<String>,
    pub coverage: RevisionCoveragePresentation,
}

impl RevisionScopePresentation {
    fn to_json(&self) -> Value {
        json!({
            "scope": self.scope.to_json(),
            "verdict": self.verdict,
            "verdict_meaning": self.verdict_meaning,
            "next_human_action": self.next_human_action,
            "selected_artifact": self.selected_artifact.as_ref().map(ArtifactPresentation::to_json),
            "artifact_links": self.artifact_links.iter().map(CheckLinkPresentation::to_json).collect::<Vec<_>>(),
            "contradictions": self.contradictions.iter().map(ContradictionPresentation::to_json).collect::<Vec<_>>(),
            "remaining_unverified": self.remaining_unverified,
            "coverage": self.coverage.to_json(),
        })
    }

    fn artifact_text(&self) -> String {
        let mut lines = vec![
            format!("Scope: {}", self.scope.display()),
            format!("Verdict: {}", self.verdict),
            format!("Meaning: {}", self.verdict_meaning),
            format!(
                "Selected artifact revision: {}",
                self.selected_artifact
                    .as_ref()
                    .map_or_else(|| "none recorded".to_owned(), ArtifactPresentation::display)
            ),
            "Artifact-link evidence:".into(),
        ];
        if self.artifact_links.is_empty() {
            lines.push("  No recorded check assessments for this scope.".into());
        }
        for check in &self.artifact_links {
            lines.push(format!("  - {}", check.display()));
        }
        if !self.contradictions.is_empty() {
            lines.push("Completion contradictions:".into());
            for contradiction in &self.contradictions {
                lines.push(format!(
                    "  - {} · {}",
                    contradiction.kind,
                    contradiction
                        .facts
                        .iter()
                        .map(FactPresentation::display)
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        }
        lines.push(format!("Next human action: {}", self.next_human_action));
        lines.join("\n")
    }
}

fn verdict_meaning(verdict: RevisionVerdict) -> &'static str {
    match verdict {
        RevisionVerdict::PassedForRecordedRevision => {
            "An explicitly recorded passing check is linked to the same recorded artifact revision selected for this exact scope; this is retained evidence for that revision only."
        }
        RevisionVerdict::PassedBeforeLaterChange => {
            "Recorded evidence shows a passing check before a later compatible change; the later change is not covered by that pass."
        }
        RevisionVerdict::FailedForRecordedRevision => {
            "An explicitly recorded failing check is linked to the same recorded artifact revision selected for this exact scope."
        }
        RevisionVerdict::NoApplicableCheckRecorded => {
            "A complete view of this exact scope has no applicable recorded check."
        }
        RevisionVerdict::RevisionOrCoverageUnknown => {
            "The retained evidence does not establish an exact recorded-revision check result: the link, revision, ordering or coverage is missing, partial, withheld, conflicting or different."
        }
    }
}

fn verdict_action(verdict: RevisionVerdict) -> &'static str {
    match verdict {
        RevisionVerdict::PassedForRecordedRevision => {
            "Review the retained evidence for the recorded revision; re-run checks if you need to verify the present checkout."
        }
        RevisionVerdict::PassedBeforeLaterChange => {
            "Review the later recorded change and run the applicable checks against it before relying on the earlier pass."
        }
        RevisionVerdict::FailedForRecordedRevision => {
            "Inspect and address the recorded failed check before relying on this handoff."
        }
        RevisionVerdict::NoApplicableCheckRecorded => {
            "Choose and record the applicable checks for this change before relying on completion."
        }
        RevisionVerdict::RevisionOrCoverageUnknown => {
            "Inspect the missing revision link or incomplete evidence coverage before relying on these checks."
        }
    }
}

fn push_unique(items: &mut Vec<String>, value: String) {
    if !value.is_empty() && !items.contains(&value) {
        items.push(value);
    }
}

fn contradiction_remaining_text(contradiction: &CompletionContradiction) -> String {
    let category = contradiction
        .check
        .as_ref()
        .map(|check| clean_text(&check.check));
    match contradiction.kind {
        CompletionContradictionKind::FailedCheck => match category {
            Some(category) => {
                format!("Recorded completion is contradicted by failed check '{category}'.")
            }
            None => "Recorded completion is contradicted by a failed check.".into(),
        },
        CompletionContradictionKind::StaleCheck => match category {
            Some(category) => format!(
                "Recorded completion is contradicted by check '{category}' passing before a later change."
            ),
            None => {
                "Recorded completion is contradicted by a passing check made stale by a later change."
                    .into()
            }
        },
        CompletionContradictionKind::FailedDelegatedWorker => {
            "Recorded completion is contradicted by a failed delegated worker scope.".into()
        }
        CompletionContradictionKind::NoApplicableCheck => {
            "Recorded completion has no applicable check recorded in the complete scope.".into()
        }
        CompletionContradictionKind::IntermittentAttempts => match category {
            Some(category) => format!(
                "Recorded completion follows both failed and passing attempts for check '{category}'."
            ),
            None => "Recorded completion follows both failed and passing lifecycle attempts.".into(),
        },
    }
}

fn build_remaining_unverified(scoped: &ScopedRevisionVerification) -> Vec<String> {
    let mut items = Vec::new();
    for check in &scoped.checks {
        let category = clean_text(&check.key.check);
        match check.verdict {
            CheckRevisionVerdict::PassedForRecordedRevision => {}
            CheckRevisionVerdict::FailedForRecordedRevision => push_unique(
                &mut items,
                format!("Check '{category}' failed for the recorded revision."),
            ),
            CheckRevisionVerdict::PassedBeforeLaterChange => {
                if check.changes_after.is_empty() {
                    push_unique(
                        &mut items,
                        format!("Check '{category}' passed before a later recorded change."),
                    );
                }
                for change in &check.changes_after {
                    push_unique(
                        &mut items,
                        format!(
                            "Reported change {} occurred after check '{category}' passed and is not covered by that pass.",
                            clean_text(&change.event_id)
                        ),
                    );
                }
            }
            CheckRevisionVerdict::OtherRevision => push_unique(
                &mut items,
                format!(
                    "Check '{category}' is linked to a different recorded revision than the selected artifact."
                ),
            ),
            CheckRevisionVerdict::RevisionUnknown => push_unique(
                &mut items,
                format!("Check '{category}' has no exact recorded-revision result."),
            ),
        }
    }
    for gap in &scoped.coverage.reasons {
        push_unique(&mut items, gap_remaining_text(*gap).to_owned());
    }
    for contradiction in &scoped.contradictions {
        push_unique(&mut items, contradiction_remaining_text(contradiction));
    }
    if scoped.verdict == RevisionVerdict::RevisionOrCoverageUnknown && items.is_empty() {
        push_unique(
            &mut items,
            "Revision linkage or coverage is not exact for this scope.".into(),
        );
    }
    if scoped.verdict == RevisionVerdict::NoApplicableCheckRecorded {
        push_unique(
            &mut items,
            "No applicable check is recorded for this exact scope.".into(),
        );
    }
    push_unique(&mut items, UNRECORDED_WORK_LIMITATION.into());
    push_unique(&mut items, CHECKOUT_LIMITATION.into());
    items
}

impl RevisionScopePresentation {
    fn from_reduction(
        reduction: &RevisionVerificationReduction,
        scope: &OutcomeScopeKey,
        page_truncated: bool,
    ) -> Self {
        let Some(scoped) = reduction.scope(scope) else {
            return Self::unavailable(
                ScopeIdentity::from_scope_key(scope),
                page_truncated,
                reduction.unresolved_links,
                reduction.unattached_artifact_revisions,
                reduction.unattached_links,
            );
        };
        let artifact_links = scoped
            .checks
            .iter()
            .map(CheckLinkPresentation::from_assessment)
            .collect::<Vec<_>>();
        let contradictions = scoped
            .contradictions
            .iter()
            .map(ContradictionPresentation::from_contradiction)
            .collect::<Vec<_>>();
        let coverage = RevisionCoveragePresentation {
            scope_retained: true,
            complete: scoped.coverage.is_complete(),
            outcome_coverage: coverage_state_label(scoped.coverage.outcome_coverage),
            page_truncated: scoped.coverage.page_truncated,
            outcome_truncated: scoped.coverage.outcome_truncated,
            artifacts_truncated: scoped.coverage.artifacts_truncated,
            links_truncated: scoped.coverage.links_truncated,
            contradictions_truncated: scoped.coverage.contradictions_truncated,
            contradiction_facts_truncated: scoped.coverage.contradiction_facts_truncated,
            evidence_refs_truncated: scoped.coverage.evidence_refs_truncated,
            reasons: scoped
                .coverage
                .reasons
                .iter()
                .copied()
                .map(gap_label)
                .collect(),
            unresolved_links: reduction.unresolved_links,
            unattached_artifact_revisions: reduction.unattached_artifact_revisions,
            unattached_links: reduction.unattached_links,
        };
        Self {
            scope: ScopeIdentity::from_scope_key(&scoped.scope),
            verdict: scoped.verdict.as_str(),
            verdict_meaning: verdict_meaning(scoped.verdict),
            next_human_action: verdict_action(scoped.verdict),
            selected_artifact: scoped
                .selected_artifact
                .as_ref()
                .map(ArtifactPresentation::from_artifact),
            artifact_links,
            contradictions,
            remaining_unverified: build_remaining_unverified(scoped),
            coverage,
        }
    }

    fn unavailable(
        scope: ScopeIdentity,
        page_truncated: bool,
        unresolved_links: usize,
        unattached_artifact_revisions: usize,
        unattached_links: usize,
    ) -> Self {
        Self {
            scope,
            verdict: RevisionVerdict::RevisionOrCoverageUnknown.as_str(),
            verdict_meaning: verdict_meaning(RevisionVerdict::RevisionOrCoverageUnknown),
            next_human_action: verdict_action(RevisionVerdict::RevisionOrCoverageUnknown),
            selected_artifact: None,
            artifact_links: Vec::new(),
            contradictions: Vec::new(),
            remaining_unverified: vec![
                "No exact verification scope was retained in loaded evidence.".into(),
                UNRECORDED_WORK_LIMITATION.into(),
                CHECKOUT_LIMITATION.into(),
            ],
            coverage: RevisionCoveragePresentation {
                scope_retained: false,
                complete: false,
                outcome_coverage: "unknown",
                page_truncated,
                outcome_truncated: false,
                artifacts_truncated: false,
                links_truncated: false,
                contradictions_truncated: false,
                contradiction_facts_truncated: false,
                evidence_refs_truncated: false,
                reasons: Vec::new(),
                unresolved_links,
                unattached_artifact_revisions,
                unattached_links,
            },
        }
    }

    fn unavailable_for_filter(
        filter: &ScopeFilter<'_>,
        worker: Option<String>,
        turn: Option<String>,
        page_truncated: bool,
        reduction: &RevisionVerificationReduction,
    ) -> Self {
        Self::unavailable(
            ScopeIdentity::from_filter(filter, worker, turn),
            page_truncated,
            reduction.unresolved_links,
            reduction.unattached_artifact_revisions,
            reduction.unattached_links,
        )
    }
}

/// Present one exact scope's revision-aware verification.
pub(crate) fn present_for_scope(
    observations: &[Observation],
    scope: &OutcomeScopeKey,
    snapshot_id: Option<ReadSnapshot>,
    page_truncated: bool,
) -> RevisionScopePresentation {
    let reduction = reduce_revision_verification(observations, snapshot_id, page_truncated);
    present_from_reduction(&reduction, scope, page_truncated)
}

/// Present an already reduced verification result. Used by focused tests that
/// build the ER-04 projection and ER-06 fixture outcomes directly.
pub(crate) fn present_from_reduction(
    reduction: &RevisionVerificationReduction,
    scope: &OutcomeScopeKey,
    page_truncated: bool,
) -> RevisionScopePresentation {
    RevisionScopePresentation::from_reduction(reduction, scope, page_truncated)
}

#[derive(Clone, Debug)]
pub(crate) struct ReceiptRevisionPresentation {
    pub owner: ScopeIdentity,
    pub worker_scope: &'static str,
    pub exact_turn: bool,
    pub historical: bool,
    pub page_truncated: bool,
    pub scopes: Vec<RevisionScopePresentation>,
    pub recorded_sequence: Vec<RecordedSequenceEntry>,
    pub unresolved_links: usize,
    pub unattached_artifact_revisions: usize,
    pub unattached_links: usize,
    pub remaining_unverified: Vec<String>,
    pub next_human_action: &'static str,
}

impl ReceiptRevisionPresentation {
    pub(crate) fn primary_verdict(&self) -> Option<&'static str> {
        if self.exact_turn {
            self.scopes.first().map(|scope| scope.verdict)
        } else {
            None
        }
    }

    pub(crate) fn to_json(&self, snapshot_id: ReadSnapshot, request_available: bool) -> Value {
        let owner = {
            let mut value = self.owner.to_json();
            value["worker_scope"] = json!(self.worker_scope);
            value["snapshot_id"] = json!(snapshot_id.to_string());
            value
        };
        let revision_coverage = match (self.exact_turn, self.scopes.first()) {
            (true, Some(scope)) => {
                let mut value = scope.coverage.to_json();
                value["historical"] = json!(self.historical);
                value["scope_count"] = json!(self.scopes.len());
                value
            }
            _ => json!({
                "scope_retained": false,
                "complete": false,
                "historical": self.historical,
                "page_truncated": self.page_truncated,
                "scope_count": self.scopes.len(),
                "unresolved_links": self.unresolved_links,
                "unattached_artifact_revisions": self.unattached_artifact_revisions,
                "unattached_links": self.unattached_links,
            }),
        };
        json!({
            "mode": if self.exact_turn { "exact_turn" } else { "recorded_scopes" },
            "verdict": self.primary_verdict(),
            "current_worktree_verified": false,
            "owner_scope": owner,
            "request_available": request_available,
            "historical": self.historical,
            "page_truncated": self.page_truncated,
            "recorded_sequence": self.recorded_sequence.iter().map(RecordedSequenceEntry::to_json).collect::<Vec<_>>(),
            "scopes": self.scopes.iter().map(RevisionScopePresentation::to_json).collect::<Vec<_>>(),
            "revision_coverage": revision_coverage,
            "unresolved_links": self.unresolved_links,
            "unattached_artifact_revisions": self.unattached_artifact_revisions,
            "unattached_links": self.unattached_links,
            "remaining_unverified": self.remaining_unverified,
            "next_human_action": self.next_human_action,
            "note": CHECKOUT_LIMITATION,
        })
    }

    pub(crate) fn handoff_text(
        &self,
        request_available: bool,
        snapshot_id: ReadSnapshot,
    ) -> String {
        format!(
            "Request availability: {}\nOwner/scope: {} · worker scope {} · snapshot {}\nRecorded checks and changes: {} in recorded order\nRevision verdict: {}\nEvidence coverage: {}\nNext human action: {}\nLimitation: {}",
            if request_available {
                "available in loaded evidence"
            } else {
                "not available in loaded evidence; the task label is not a reconstructed request"
            },
            self.owner.display(),
            self.worker_scope,
            snapshot_id,
            self.recorded_sequence.len(),
            self.primary_verdict().unwrap_or("per recorded exact scope"),
            self.coverage_summary(),
            self.next_human_action,
            CHECKOUT_LIMITATION
        )
    }

    fn coverage_summary(&self) -> String {
        if self.scopes.is_empty() {
            return format!(
                "no exact scope retained · historical {} · page truncated {}",
                bool_word(self.historical),
                bool_word(self.page_truncated)
            );
        }
        if let Some(scope) = self.scopes.first()
            && self.exact_turn
        {
            return format!(
                "{} · complete {} · historical {} · page truncated {}",
                scope.coverage.outcome_coverage,
                bool_word(scope.coverage.complete),
                bool_word(self.historical),
                bool_word(self.page_truncated)
            );
        }
        format!(
            "{} recorded exact scope(s); review each below · historical {} · page truncated {}",
            self.scopes.len(),
            bool_word(self.historical),
            bool_word(self.page_truncated)
        )
    }

    pub(crate) fn sequence_text(&self) -> String {
        if self.recorded_sequence.is_empty() {
            "No checks or reported changes are recorded for the selected scope in loaded evidence."
                .into()
        } else {
            self.recorded_sequence
                .iter()
                .map(RecordedSequenceEntry::display)
                .collect::<Vec<_>>()
                .join("\n")
        }
    }

    pub(crate) fn artifact_evidence_text(&self) -> String {
        if self.scopes.is_empty() {
            "No exact verification scope was retained in loaded evidence; artifact-link verification is unavailable."
                .into()
        } else {
            self.scopes
                .iter()
                .map(RevisionScopePresentation::artifact_text)
                .collect::<Vec<_>>()
                .join("\n\n")
        }
    }

    pub(crate) fn remaining_text(&self) -> String {
        if self.remaining_unverified.is_empty() {
            "No remaining unverified work is recorded for the selected scope.".into()
        } else {
            self.remaining_unverified
                .iter()
                .map(|item| format!("- {item}"))
                .collect::<Vec<_>>()
                .join("\n")
        }
    }

    pub(crate) fn coverage_text(&self) -> String {
        let mut lines = Vec::new();
        if self.scopes.is_empty() {
            lines.push("No exact verification scope was retained in loaded evidence.".into());
        }
        for scope in &self.scopes {
            lines.push(format!("Scope: {}", scope.scope.display()));
            lines.push(scope.coverage.text());
        }
        lines.push(format!(
            "Historical records: {}",
            if self.historical {
                "yes · revisions on this page may be superseded"
            } else {
                "no"
            }
        ));
        lines.push(format!(
            "Page truncated: {} · unresolved artifact links: {} · unattached artifact revisions: {} · unattached links: {}",
            bool_word(self.page_truncated),
            self.unresolved_links,
            self.unattached_artifact_revisions,
            self.unattached_links
        ));
        lines.join("\n")
    }

    pub(crate) fn next_action_text(&self) -> String {
        let mut lines = vec![self.next_human_action.to_owned()];
        if self.scopes.len() > 1 {
            for scope in &self.scopes {
                lines.push(format!(
                    "- {}: {}",
                    scope.scope.display(),
                    scope.next_human_action
                ));
            }
        }
        lines.join("\n")
    }
}

fn row_in_scope(
    row: &Observation,
    filter: &ScopeFilter<'_>,
    wanted_worker: Option<&str>,
    wanted_turn: Option<&str>,
) -> bool {
    if row.identity.scope != ObservationScope::Session
        || row.harness_id.as_str() != filter.source_id
        || row.identity.session_id.as_deref() != Some(filter.session_id)
    {
        return false;
    }
    let worker = clean_optional(row.identity.worker_id.as_deref());
    match wanted_worker {
        Some(wanted) if worker.as_deref() != Some(wanted) => return false,
        None if wanted_turn.is_some() && worker.is_some() => return false,
        _ => {}
    }
    if let Some(turn) = wanted_turn
        && clean_optional(row.identity.turn_id.as_deref()).as_deref() != Some(turn)
    {
        return false;
    }
    true
}

fn build_recorded_sequence(
    observations: &[Observation],
    filter: &ScopeFilter<'_>,
    wanted_worker: Option<&str>,
    wanted_turn: Option<&str>,
) -> Vec<RecordedSequenceEntry> {
    let mut latest: BTreeMap<(&str, &str), &Observation> = BTreeMap::new();
    for row in observations {
        if !row_in_scope(row, filter, wanted_worker, wanted_turn) {
            continue;
        }
        let current = latest
            .entry((row.harness_id.as_str(), row.event_id.as_str()))
            .or_insert(row);
        if row.revision > current.revision {
            *current = row;
        }
    }
    let mut rows: Vec<&Observation> = latest.into_values().collect();
    rows.sort_unstable_by_key(|row| {
        (
            row.observed_at_unix_ns,
            row.harness_id.as_str(),
            row.event_id.as_str(),
            row.revision,
        )
    });
    let mut sequence = Vec::new();
    for row in rows {
        match &row.kind {
            ObservationKind::Check { category, result } => {
                let result_label = match result.as_str() {
                    "passed" => "passed",
                    "failed" => "failed",
                    _ => "unknown",
                };
                let category = clean_text(category);
                sequence.push(RecordedSequenceEntry {
                    kind: "check",
                    event_id: clean_text(&row.event_id),
                    revision: row.revision,
                    observed_at_unix_ns: row.observed_at_unix_ns,
                    summary: format!("Check · {category} · {result_label}"),
                    detail: SequenceDetail::Check {
                        category,
                        result: result_label,
                    },
                });
            }
            ObservationKind::FileEdit(edit) => sequence.push(RecordedSequenceEntry {
                kind: "file_edit",
                event_id: clean_text(&row.event_id),
                revision: row.revision,
                observed_at_unix_ns: row.observed_at_unix_ns,
                summary: format!(
                    "Reported edit · +{} added · {} updated · {} deleted · {} moved",
                    edit.added, edit.updated, edit.deleted, edit.moved
                ),
                detail: SequenceDetail::FileEdit {
                    added: edit.added,
                    updated: edit.updated,
                    deleted: edit.deleted,
                    moved: edit.moved,
                },
            }),
            ObservationKind::FileChange(change) => {
                let noun = if change.files == 1 {
                    "target"
                } else {
                    "targets"
                };
                sequence.push(RecordedSequenceEntry {
                    kind: "file_change",
                    event_id: clean_text(&row.event_id),
                    revision: row.revision,
                    observed_at_unix_ns: row.observed_at_unix_ns,
                    summary: format!("{} reported {noun} · write unverified", change.files),
                    detail: SequenceDetail::FileChange {
                        files: change.files,
                    },
                });
            }
            _ => {}
        }
    }
    sequence
}

/// Present the artifact-aware receipt for a requested review scope.
pub(crate) fn receipt_presentation(
    observations: &[Observation],
    scope: ScopeFilter<'_>,
    snapshot_id: Option<ReadSnapshot>,
    page_truncated: bool,
    historical: bool,
) -> ReceiptRevisionPresentation {
    let wanted_worker = clean_optional(scope.worker_id);
    let wanted_turn = clean_optional(scope.turn_id);
    let exact_turn = wanted_turn.is_some();
    let worker_scope = if scope.worker_id.is_some() {
        "exact"
    } else if scope.turn_id.is_none() {
        "all_recorded"
    } else {
        "workerless"
    };
    let reduction = reduce_revision_verification(observations, snapshot_id, page_truncated);
    let mut scopes = Vec::new();
    match ExtensionId::parse(scope.source_id) {
        Ok(source) if exact_turn => {
            let key = OutcomeScopeKey {
                source_id: source,
                session_id: scope.session_id.to_owned(),
                worker_id: wanted_worker.clone(),
                turn_id: wanted_turn.clone(),
            };
            scopes.push(RevisionScopePresentation::from_reduction(
                &reduction,
                &key,
                page_truncated,
            ));
        }
        Ok(source) => {
            for scoped in &reduction.scopes {
                if scoped.scope.source_id != source || scoped.scope.session_id != scope.session_id {
                    continue;
                }
                if let Some(worker) = &wanted_worker
                    && scoped.scope.worker_id.as_deref() != Some(worker.as_str())
                {
                    continue;
                }
                scopes.push(RevisionScopePresentation::from_reduction(
                    &reduction,
                    &scoped.scope,
                    page_truncated,
                ));
            }
        }
        Err(_) if exact_turn => {
            scopes.push(RevisionScopePresentation::unavailable_for_filter(
                &scope,
                wanted_worker.clone(),
                wanted_turn.clone(),
                page_truncated,
                &reduction,
            ));
        }
        Err(_) => {}
    }

    let primary = if exact_turn { scopes.first() } else { None };
    let remaining_unverified = if let Some(primary) = primary {
        primary.remaining_unverified.clone()
    } else {
        let mut items = Vec::new();
        for scope in &scopes {
            for item in &scope.remaining_unverified {
                push_unique(&mut items, item.clone());
            }
        }
        if items.is_empty() {
            items.push("No exact verification scope was retained in loaded evidence.".into());
            items.push(UNRECORDED_WORK_LIMITATION.into());
            items.push(CHECKOUT_LIMITATION.into());
        }
        items
    };
    let next_human_action = if let Some(primary) = primary {
        primary.next_human_action
    } else if scopes.is_empty() {
        "Select an exact recorded turn to read revision-aware verification; no session-wide verdict is asserted."
    } else {
        "Review each recorded exact scope; no single session-wide verdict is asserted."
    };
    let recorded_sequence = build_recorded_sequence(
        observations,
        &scope,
        wanted_worker.as_deref(),
        wanted_turn.as_deref(),
    );
    ReceiptRevisionPresentation {
        owner: ScopeIdentity::from_filter(&scope, wanted_worker, wanted_turn),
        worker_scope,
        exact_turn,
        historical,
        page_truncated,
        scopes,
        recorded_sequence,
        unresolved_links: reduction.unresolved_links,
        unattached_artifact_revisions: reduction.unattached_artifact_revisions,
        unattached_links: reduction.unattached_links,
        remaining_unverified,
        next_human_action,
    }
}

fn observation_from_page(row: &Value) -> Option<Observation> {
    let kind_value = row.get("observation")?;
    let kind_name = kind_value.get("kind")?.as_str()?;
    if !matches!(
        kind_name,
        "lifecycle"
            | "check"
            | "file_edit"
            | "file_change"
            | "diagnostic"
            | "native_request"
            | "permission_decision"
            | "worker_spawn"
            | "worker_launch"
            | "relationship"
            | "artifact_revision"
    ) {
        return None;
    }
    let harness_id = ExtensionId::parse(row.get("harness_id")?.as_str()?).ok()?;
    let event_id = row.get("event_id")?.as_str()?.to_owned();
    let revision = u32::try_from(row.get("revision")?.as_u64()?).ok()?;
    let observed_at_unix_ns = match row.get("observed_at_unix_ns")? {
        Value::String(text) => text.parse::<u64>().ok()?,
        Value::Number(number) => number.as_u64()?,
        _ => return None,
    };
    let identity: ObservationIdentity =
        serde_json::from_value(row.get("identity")?.clone()).ok()?;
    let kind: ObservationKind = serde_json::from_value(kind_value.clone()).ok()?;
    Some(Observation {
        harness_id,
        event_id,
        revision,
        identity,
        observed_at_unix_ns,
        kind,
    })
}

/// Reconstruct only the admitted metadata observations relevant to revision
/// verification from the receipt page JSON. Unknown fields on a row reject
/// that row rather than carrying private payload text into presentation.
pub(crate) fn observations_from_page(observations: &Value) -> Vec<Observation> {
    observations.as_array().map_or_else(Vec::new, |rows| {
        rows.iter().filter_map(observation_from_page).collect()
    })
}
