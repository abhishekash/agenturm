//! Configured-provider capability-report registration and privacy check.
//!
//! The fixture is synthetic and uses an unfamiliar plugin id: it must enter
//! the same registry as any provider without a provider-name branch.

use agenturm_protocol::capability_report::{
    CapabilityDimension, CapabilityLimitation, CapabilityRegistrationError, CapabilityRegistry,
    ProviderCapabilityDescriptor, ProviderOrigin, QualificationProvenance,
};
use serde_json::json;

const CONFIGURED_PROVIDER_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../test-support/fixtures/capability_report/configured_provider.json"
));

fn configured_descriptor() -> ProviderCapabilityDescriptor {
    serde_json::from_str(CONFIGURED_PROVIDER_JSON)
        .expect("synthetic configured capability descriptor parses")
}

#[test]
fn configured_provider_descriptor_registers_without_bundled_names_or_branches() {
    let descriptor = configured_descriptor();
    assert_eq!(descriptor.plugin_id, "fixture.capability-report.configured");
    assert_eq!(descriptor.origin, ProviderOrigin::Configured);

    let mut registry = CapabilityRegistry::new();
    registry
        .register(descriptor.clone())
        .expect("synthetic configured provider registers through the normal path");
    assert_eq!(
        registry.register(descriptor.clone()).unwrap_err(),
        CapabilityRegistrationError::DuplicateProvider
    );

    // A second unfamiliar provider registers identically with no name-dependent
    // dispatch.
    let mut alternate = descriptor.clone();
    alternate.plugin_id = "fixture.capability-report.alternate".into();
    alternate.display_name = "Alternate synthetic provider".into();
    registry
        .register(alternate.clone())
        .expect("alternate neutral provider registers identically");

    let report = registry.report();
    assert_eq!(report.summary.providers, 2);
    assert_eq!(report.summary.live_qualified, 0);
    assert_eq!(report.summary.synthetic_only, 12);
    assert_eq!(report.summary.unsupported, 4);
    assert_eq!(report.summary.unknown, 10);
    assert_eq!(report.providers[0].plugin_id, alternate.plugin_id);
    assert_eq!(report.providers[1].plugin_id, descriptor.plugin_id);
    for provider in &report.providers {
        assert_eq!(provider.origin, ProviderOrigin::Configured);
        assert_eq!(
            provider
                .assessment(CapabilityDimension::Approvals)
                .unwrap()
                .limitations,
            [CapabilityLimitation::RequestsWithoutDecision]
        );
        assert_eq!(
            provider
                .assessment(CapabilityDimension::Errors)
                .unwrap()
                .provenance,
            QualificationProvenance::Unsupported
        );
        assert_eq!(
            provider
                .assessment(CapabilityDimension::Workers)
                .unwrap()
                .provenance,
            QualificationProvenance::Unknown
        );
        assert!(
            provider.dimensions.iter().all(|assessment| {
                assessment.provenance != QualificationProvenance::LiveQualified
            })
        );
    }

    // The fixture never names a bundled provider; registration stayed neutral.
    for bundled in ["codex", "claude", "kiro", "opencode", "pi", "example.rust-"] {
        assert!(!CONFIGURED_PROVIDER_JSON.contains(bundled));
    }
    let outputs = [
        report.to_json_pretty().unwrap(),
        report.render_markdown(),
        report.render_html(),
    ];
    for output in &outputs {
        assert!(!output.contains("example.rust-"));
        for forbidden in ["/tmp/", "/home/", "/Users/", "PRIVATE_", "token="] {
            assert!(!output.contains(forbidden), "output leaked {forbidden}");
        }
    }
}

#[test]
fn configured_descriptor_rejects_unknown_private_fields_and_paths() {
    let base: serde_json::Value =
        serde_json::from_str(CONFIGURED_PROVIDER_JSON).expect("fixture is JSON");
    let mut with_extra = base.clone();
    with_extra
        .as_object_mut()
        .unwrap()
        .insert("raw_path".into(), json!("/home/operator/private.json"));
    let error = serde_json::from_value::<ProviderCapabilityDescriptor>(with_extra).unwrap_err();
    assert!(!error.to_string().contains("operator"));
    assert!(!error.to_string().contains("private.json"));

    let mut with_path_label = base;
    with_path_label["display_name"] = json!("/home/operator/private.json");
    let mut registry = CapabilityRegistry::new();
    let error = registry
        .register(
            serde_json::from_value::<ProviderCapabilityDescriptor>(with_path_label)
                .expect("shape parses; registry validates the label"),
        )
        .unwrap_err();
    assert_eq!(error, CapabilityRegistrationError::InvalidDisplayName);
    assert!(!error.to_string().contains("operator"));
}
