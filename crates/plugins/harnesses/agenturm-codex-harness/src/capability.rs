//! Static, metadata-only evidence capability descriptor for the Codex reader.
//!
//! These declarations summarize existing synthetic fixture coverage and the
//! bounded facts this crate currently emits. They do not probe an installed
//! provider or claim live qualification.

use agenturm_protocol::capability_report::{
    CapabilityDimension as Dimension, CapabilityLimitation as Limitation,
    ProviderCapabilityDescriptor, ProviderOrigin, QualificationProvenance as Provenance,
};

pub fn descriptor() -> ProviderCapabilityDescriptor {
    ProviderCapabilityDescriptor::new(
        "example.rust-codex-harness",
        "Codex",
        ProviderOrigin::Bundled,
    )
    .with_dimension(Dimension::Prompts, Provenance::SyntheticOnly)
    .with_dimension(Dimension::Checks, Provenance::SyntheticOnly)
    .with_dimension(Dimension::Edits, Provenance::SyntheticOnly)
    .with_dimension(Dimension::Errors, Provenance::SyntheticOnly)
    .with_limited_dimension(
        Dimension::Approvals,
        Provenance::SyntheticOnly,
        [Limitation::RequestsWithoutDecision],
    )
    .with_limited_dimension(
        Dimension::Workers,
        Provenance::SyntheticOnly,
        [Limitation::RelationshipOnly],
    )
    .with_dimension(Dimension::Usage, Provenance::SyntheticOnly)
    .with_dimension(Dimension::RevisionEvidence, Provenance::Unsupported)
    .with_limited_dimension(
        Dimension::TerminalHandoff,
        Provenance::SyntheticOnly,
        [Limitation::LocateLinuxOnly],
    )
    .with_dimension(Dimension::LocalCollection, Provenance::SyntheticOnly)
    .with_dimension(Dimension::BrokerCollection, Provenance::Unknown)
    .with_dimension(Dimension::LinuxPlatform, Provenance::SyntheticOnly)
    .with_dimension(Dimension::MacosPlatform, Provenance::Unknown)
}
