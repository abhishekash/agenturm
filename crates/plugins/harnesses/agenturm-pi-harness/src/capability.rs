//! Static, metadata-only evidence capability descriptor for the Pi reader.
//! Synthetic coverage only; no installed provider is probed.

use agenturm_protocol::capability_report::{
    CapabilityDimension as Dimension, CapabilityLimitation as Limitation,
    ProviderCapabilityDescriptor, ProviderOrigin, QualificationProvenance as Provenance,
};

pub fn descriptor() -> ProviderCapabilityDescriptor {
    ProviderCapabilityDescriptor::new("example.rust-pi-harness", "Pi", ProviderOrigin::Bundled)
        .with_dimension(Dimension::Prompts, Provenance::SyntheticOnly)
        .with_dimension(Dimension::Checks, Provenance::SyntheticOnly)
        .with_dimension(Dimension::Edits, Provenance::SyntheticOnly)
        .with_dimension(Dimension::Errors, Provenance::SyntheticOnly)
        .with_dimension(Dimension::Approvals, Provenance::Unsupported)
        .with_limited_dimension(
            Dimension::Workers,
            Provenance::SyntheticOnly,
            [Limitation::RelationshipOnly],
        )
        .with_dimension(Dimension::Usage, Provenance::SyntheticOnly)
        .with_dimension(Dimension::RevisionEvidence, Provenance::Unsupported)
        .with_dimension(Dimension::TerminalHandoff, Provenance::Unsupported)
        .with_dimension(Dimension::LocalCollection, Provenance::SyntheticOnly)
        .with_dimension(Dimension::BrokerCollection, Provenance::Unknown)
        .with_dimension(Dimension::LinuxPlatform, Provenance::SyntheticOnly)
        .with_dimension(Dimension::MacosPlatform, Provenance::Unknown)
}
