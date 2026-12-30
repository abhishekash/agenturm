//! Local metadata-only capability report composition.
//!
//! Registers the bundled provider descriptors through the ordinary capability
//! registry and optionally adds descriptors contributed by configured
//! providers. It never performs discovery, reads configuration, probes an
//! installation or contacts a provider.

use agenturm_protocol::capability_report::{
    CapabilityRegistrationError, CapabilityRegistry, CapabilityReport, ProviderCapabilityDescriptor,
};

/// Registers the bundled provider descriptors into an existing registry.
pub fn register_bundled(
    registry: &mut CapabilityRegistry,
) -> Result<(), CapabilityRegistrationError> {
    registry.register(agenturm_claude_harness::capability::descriptor())?;
    registry.register(agenturm_codex_harness::capability::descriptor())?;
    registry.register(agenturm_kiro_harness::capability::descriptor())?;
    registry.register(agenturm_opencode_harness::capability::descriptor())?;
    registry.register(agenturm_pi_harness::capability::descriptor())?;
    Ok(())
}

/// Fresh registry containing only the bundled provider descriptors.
pub fn bundled_registry() -> Result<CapabilityRegistry, CapabilityRegistrationError> {
    let mut registry = CapabilityRegistry::new();
    register_bundled(&mut registry)?;
    Ok(registry)
}

/// Report for bundled providers plus explicitly supplied configured descriptors.
pub fn report_with_configured(
    configured: &[ProviderCapabilityDescriptor],
) -> Result<CapabilityReport, CapabilityRegistrationError> {
    let mut registry = bundled_registry()?;
    for descriptor in configured {
        registry.register(descriptor.clone())?;
    }
    Ok(registry.report())
}

/// Local bundled report without any configured or probed provider data.
pub fn bundled_report() -> Result<CapabilityReport, CapabilityRegistrationError> {
    Ok(bundled_registry()?.report())
}
