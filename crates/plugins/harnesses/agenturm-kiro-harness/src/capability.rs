//! Static, metadata-only evidence capability descriptor for the Kiro reader.
//!
//! The synthetic replay establishes request and closure handling without an
//! inferred permission decision. Native Kiro live qualification has not run and
//! is never claimed here.

use agenturm_protocol::capability_report::{
    CapabilityDimension as Dimension, CapabilityLimitation as Limitation,
    ProviderCapabilityDescriptor, ProviderOrigin, QualificationProvenance as Provenance,
};

pub fn descriptor() -> ProviderCapabilityDescriptor {
    ProviderCapabilityDescriptor::new("example.rust-kiro-harness", "Kiro", ProviderOrigin::Bundled)
        .with_dimension(Dimension::Prompts, Provenance::SyntheticOnly)
        .with_dimension(Dimension::Checks, Provenance::Unsupported)
        .with_dimension(Dimension::Edits, Provenance::Unsupported)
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
        .with_limited_dimension(
            Dimension::Usage,
            Provenance::SyntheticOnly,
            [Limitation::CreditUsageOnly],
        )
        .with_dimension(Dimension::RevisionEvidence, Provenance::Unsupported)
        .with_limited_dimension(
            Dimension::TerminalHandoff,
            Provenance::SyntheticOnly,
            [Limitation::LocateLinuxOnly, Limitation::NoCopyResume],
        )
        .with_dimension(Dimension::LocalCollection, Provenance::SyntheticOnly)
        .with_dimension(Dimension::BrokerCollection, Provenance::Unknown)
        .with_dimension(Dimension::LinuxPlatform, Provenance::SyntheticOnly)
        .with_dimension(Dimension::MacosPlatform, Provenance::Unknown)
}
