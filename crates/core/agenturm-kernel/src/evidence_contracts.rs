//! Shared provider-neutral evidence contracts for reviewable completion.
//!
//! These bounded types describe retained evidence only: an explicit artifact
//! revision observation, the recorded-or-inferred linkage between a fact and
//! an artifact, per-scope capture coverage, and references from exception or
//! review views to exact admitted facts. They carry metadata and [`FactRef`]
//! identities only: no prompt text, command text, file paths, diffs, payloads
//! or model-generated prose cross this boundary.
//!
//! Every state distinction is explicit. In particular:
//! - [`EvidenceBasis::InferredFromScope`] is never an exact revision link;
//! - [`EvidenceBasis::Recorded`] with a missing revision is not an exact match;
//! - [`CaptureState::Unsupported`] is not zero and not missing;
//! - a recorded pass describes retained evidence, never independent
//!   attestation of a current worktree.
//!
//! Compatibility: every record rejects unknown fields. Optional fields added
//! after version 1 must carry a serde default so existing payloads continue to
//! deserialize. Existing work-summary and observation payloads remain
//! unchanged.

use crate::verification_outcome::OutcomeScopeKey;
use crate::work_summary::{CoverageReason, CoverageState, EvidenceCoverage, FactRef, SummaryValue};
use crate::{ExtensionId, ReadSnapshot};
use serde::{Deserialize, Deserializer, Serialize};
use std::fmt;

pub const EVIDENCE_CONTRACT_VERSION: u16 = 1;
pub const MAX_ARTIFACT_KIND_BYTES: usize = 64;
pub const MAX_ARTIFACT_REVISION_BYTES: usize = 256;
pub const MAX_CAPTURE_CLASSES: usize = 16;
pub const MAX_CAPTURE_REASONS: usize = 16;
pub const MAX_REVIEW_EVIDENCE_REFS: usize = 32;

/// A rejected bounded evidence token. The raw value is never included.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidEvidenceToken;

impl fmt::Display for InvalidEvidenceToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("invalid bounded evidence token")
    }
}

impl std::error::Error for InvalidEvidenceToken {}

fn valid_opaque_token(value: &str, max_bytes: usize) -> bool {
    !value.is_empty()
        && value.len() <= max_bytes
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
        && !value.contains("..")
}

/// Bounded provider-neutral artifact kind token such as `workspace` or
/// `git_commit`. Paths and free text are rejected by construction.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct ArtifactKind(String);

impl ArtifactKind {
    pub fn parse(value: impl Into<String>) -> Result<Self, InvalidEvidenceToken> {
        let value = value.into();
        valid_opaque_token(&value, MAX_ARTIFACT_KIND_BYTES)
            .then_some(Self(value))
            .ok_or(InvalidEvidenceToken)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ArtifactKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for ArtifactKind {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::parse(value).map_err(|_| serde::de::Error::custom("invalid artifact kind"))
    }
}

/// Opaque producer revision or digest token. It is bounded metadata, never a
/// path, command line, diff or content body.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct ArtifactRevisionToken(String);

impl ArtifactRevisionToken {
    pub fn parse(value: impl Into<String>) -> Result<Self, InvalidEvidenceToken> {
        let value = value.into();
        valid_opaque_token(&value, MAX_ARTIFACT_REVISION_BYTES)
            .then_some(Self(value))
            .ok_or(InvalidEvidenceToken)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ArtifactRevisionToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for ArtifactRevisionToken {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::parse(value).map_err(|_| serde::de::Error::custom("invalid artifact revision token"))
    }
}

/// How an artifact revision observation was obtained. None of these claims
/// attestation of a different worktree or of unobserved content.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactRevisionOrigin {
    /// Explicitly reported by the producer for this exact fact.
    ProducerDeclared,
    /// Captured from an explicitly authorized workspace observation.
    AuthorizedWorkspaceCapture,
    /// The origin is not retained for this scope.
    #[default]
    Unknown,
    /// The origin exists but is withheld at this boundary.
    Withheld,
}

impl ArtifactRevisionOrigin {
    pub fn is_recorded(self) -> bool {
        matches!(
            self,
            Self::ProducerDeclared | Self::AuthorizedWorkspaceCapture
        )
    }
}

/// One bounded artifact revision observation anchored to an exact admitted
/// fact. Missing or withheld revisions stay explicit and never become guesses.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactRevision {
    pub artifact_kind: ArtifactKind,
    #[serde(default)]
    pub revision: SummaryValue<ArtifactRevisionToken>,
    #[serde(default)]
    pub origin: ArtifactRevisionOrigin,
    pub fact: FactRef,
}

impl ArtifactRevision {
    /// Exact source/session/worker/turn scope of the carrying observation.
    pub fn scope(&self) -> Option<OutcomeScopeKey> {
        fact_scope(&self.fact)
    }

    /// A known opaque revision token. `Partial`, `Unknown`, `Withheld`,
    /// `Absent` and `NotApplicable` are never exact revisions.
    pub fn known_revision(&self) -> Option<&ArtifactRevisionToken> {
        match &self.revision {
            SummaryValue::Known(revision) => Some(revision),
            _ => None,
        }
    }

    /// True only when both records name the same artifact kind and the same
    /// explicitly known revision token. Missing or inferred values never
    /// satisfy this comparison.
    pub fn same_revision(&self, other: &Self) -> bool {
        self.artifact_kind == other.artifact_kind
            && self
                .known_revision()
                .is_some_and(|revision| other.known_revision() == Some(revision))
    }
}

/// How a retained fact relates to an artifact revision.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceBasis {
    /// An explicit recorded link supplied for this fact.
    Recorded,
    /// Only same-scope presence supports the association. Never exact.
    InferredFromScope,
    /// No usable link evidence was retained.
    #[default]
    Unknown,
    /// Link evidence exists but disclosure is withheld at this boundary.
    Withheld,
}

impl EvidenceBasis {
    pub fn is_recorded(self) -> bool {
        self == Self::Recorded
    }

    pub fn is_inferred_from_scope(self) -> bool {
        self == Self::InferredFromScope
    }

    pub fn is_withheld(self) -> bool {
        self == Self::Withheld
    }
}

/// Explicit linkage between one fact and an artifact revision. An inferred or
/// withheld basis can never be read as an exact recorded match.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactLinkEvidence {
    pub basis: EvidenceBasis,
    pub fact: FactRef,
    #[serde(default)]
    pub artifact: SummaryValue<ArtifactRevision>,
}

impl ArtifactLinkEvidence {
    /// Exact source/session/worker/turn scope of the linked fact.
    pub fn scope(&self) -> Option<OutcomeScopeKey> {
        fact_scope(&self.fact)
    }

    /// The recorded artifact revision for this exact fact. Returns `None` for
    /// inferred, unknown or withheld linkage, and for a recorded link whose
    /// artifact or revision is not explicitly known.
    pub fn exact_recorded_artifact(&self) -> Option<&ArtifactRevision> {
        if !self.basis.is_recorded() {
            return None;
        }
        let SummaryValue::Known(artifact) = &self.artifact else {
            return None;
        };
        artifact.known_revision()?;
        Some(artifact)
    }
}

/// Capture quality for one bounded evidence class.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureState {
    Captured,
    Partial,
    MetadataOnly,
    Unsupported,
    Unavailable,
    Unknown,
}

impl CaptureState {
    pub fn is_complete(self) -> bool {
        self == Self::Captured
    }

    pub fn is_unsupported(self) -> bool {
        self == Self::Unsupported
    }
}

/// Decision-relevant evidence classes tracked per bounded scope.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureClass {
    Prompts,
    Commands,
    Checks,
    ReportedEdits,
    DelegatedWorkerLinks,
    RevisionLinks,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureReason {
    MetadataOnly,
    UnsupportedBySource,
    SourceUnavailable,
    PermissionDenied,
    CollectorDelayed,
    SourceReadFailed,
    BackfillLimited,
    PageLimited,
    CollectionLimited,
    RevisionLinkageUnavailable,
    Unknown,
}

fn default_evidence_coverage() -> EvidenceCoverage {
    EvidenceCoverage {
        state: CoverageState::Unknown,
        page_truncated: false,
        collection_truncated: false,
        retained_observations: None,
        receipt_sequence: None,
        snapshot_id: None,
        reasons: Vec::new(),
    }
}

/// Bounded source or run scope for capture coverage. Source-only coverage
/// leaves the session/worker/turn fields absent.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureScope {
    pub source_id: ExtensionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<ReadSnapshot>,
}

impl CaptureScope {
    /// Exact run scope when a session identity is present. Empty optional
    /// identities stay `None` rather than matching named workers or turns.
    pub fn outcome_scope(&self) -> Option<OutcomeScopeKey> {
        let session_id = self
            .session_id
            .as_deref()
            .filter(|session| !session.is_empty())?;
        Some(OutcomeScopeKey {
            source_id: self.source_id.clone(),
            session_id: session_id.to_owned(),
            worker_id: clean_optional(self.worker_id.as_deref()),
            turn_id: clean_optional(self.turn_id.as_deref()),
        })
    }

    pub fn is_valid(&self) -> bool {
        self.session_id
            .as_deref()
            .is_none_or(|value| valid_identity_part(value, 512))
            && self
                .worker_id
                .as_deref()
                .is_none_or(|value| valid_identity_part(value, 512))
            && self
                .turn_id
                .as_deref()
                .is_none_or(|value| valid_identity_part(value, 512))
    }
}

/// One class of captured evidence with explicit retained/observed counts.
/// Unsupported classes must not carry zero counts: their state is the fact.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureClassCoverage {
    pub class: CaptureClass,
    pub state: CaptureState,
    #[serde(default)]
    pub observed: SummaryValue<u64>,
    #[serde(default)]
    pub expected: SummaryValue<u64>,
    #[serde(default)]
    pub reasons: Vec<CaptureReason>,
}

impl CaptureClassCoverage {
    pub fn is_valid(&self) -> bool {
        self.reasons.len() <= MAX_CAPTURE_REASONS
            && (self.state != CaptureState::Unsupported
                || (!matches!(self.observed, SummaryValue::Known(_))
                    && !matches!(self.expected, SummaryValue::Known(_))))
    }
}

/// Bounded capture-quality projection for one scope. It reuses the existing
/// [`EvidenceCoverage`] bounds and keeps unsupported/metadata-only/unavailable
/// classes separate from zero or missing evidence.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureCoverage {
    pub scope: CaptureScope,
    pub state: CaptureState,
    #[serde(default = "default_evidence_coverage")]
    pub evidence: EvidenceCoverage,
    #[serde(default)]
    pub classes: Vec<CaptureClassCoverage>,
    #[serde(default)]
    pub classes_truncated: bool,
    #[serde(default)]
    pub reasons: Vec<CaptureReason>,
}

impl CaptureCoverage {
    pub fn class(&self, class: CaptureClass) -> Option<&CaptureClassCoverage> {
        self.classes.iter().find(|entry| entry.class == class)
    }

    pub fn is_bounded(&self) -> bool {
        self.classes.len() <= MAX_CAPTURE_CLASSES
            && self.reasons.len() <= MAX_CAPTURE_REASONS
            && self.evidence.reasons.len() <= MAX_CAPTURE_REASONS
            && self.classes.iter().all(|class| class.is_valid())
    }

    pub fn is_valid(&self) -> bool {
        self.is_bounded() && self.scope.is_valid()
    }

    pub fn is_complete(&self) -> bool {
        self.state == CaptureState::Captured
            && self.evidence.state == CoverageState::Complete
            && !self.evidence.page_truncated
            && !self.evidence.collection_truncated
            && !self.classes_truncated
            && self
                .classes
                .iter()
                .all(|class| class.state == CaptureState::Captured)
    }

    pub fn has_evidence_reason(&self, reason: CoverageReason) -> bool {
        self.evidence.reasons.contains(&reason)
    }
}

/// Role of one retained fact in an exception or review explanation.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceReferenceKind {
    Request,
    RequestResolution,
    Outcome,
    Check,
    Change,
    Failure,
    Diagnostic,
    ArtifactRevision,
    ArtifactLink,
    CoverageGap,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceReferenceRole {
    #[default]
    Primary,
    Supporting,
    Contradicting,
    Context,
}

/// Bounded reference from an exception candidate or review receipt to one
/// exact admitted fact. It carries only the closed role vocabulary and the
/// provider-neutral fact identity.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceReference {
    pub kind: EvidenceReferenceKind,
    pub fact: FactRef,
    #[serde(default)]
    pub role: EvidenceReferenceRole,
}

impl EvidenceReference {
    pub fn scope(&self) -> Option<OutcomeScopeKey> {
        fact_scope(&self.fact)
    }
}

/// Shared name for references used by exception candidates.
pub type ExceptionEvidenceRef = EvidenceReference;
/// Shared name for references used by review projections and receipts.
pub type ReviewEvidenceRef = EvidenceReference;

/// Exact source/session/worker/turn scope of an admitted fact reference.
/// Missing or empty session identity returns `None`; empty optional worker or
/// turn identities collapse to `None` and never match named ones.
pub fn fact_scope(fact: &FactRef) -> Option<OutcomeScopeKey> {
    let session_id = fact
        .session_id
        .as_deref()
        .filter(|session| !session.is_empty())?;
    Some(OutcomeScopeKey {
        source_id: fact.source_id.clone(),
        session_id: session_id.to_owned(),
        worker_id: clean_optional(fact.worker_id.as_deref()),
        turn_id: clean_optional(fact.turn_id.as_deref()),
    })
}

fn clean_optional(value: Option<&str>) -> Option<String> {
    value.filter(|part| !part.is_empty()).map(str::to_owned)
}

fn valid_identity_part(value: &str, max_bytes: usize) -> bool {
    !value.is_empty()
        && value.len() <= max_bytes
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:/-".contains(&byte))
}

#[cfg(test)]
mod tests;
