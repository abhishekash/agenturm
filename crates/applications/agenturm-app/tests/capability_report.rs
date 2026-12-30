//! Local capability matrix composition, registration, privacy and documentation
//! consistency checks. All descriptors are static or synthetic; no provider
//! installation, configuration or personal transcript is read.

use agenturm_app::capability_report::{
    bundled_registry, bundled_report, register_bundled, report_with_configured,
};
use agenturm_protocol::capability_report::{
    CapabilityDimension, CapabilityLimitation, CapabilityRegistry, ProviderCapabilityDescriptor,
    ProviderOrigin, QualificationProvenance,
};
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

const CONFIGURED_PROVIDER_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../crates/test-support/fixtures/capability_report/configured_provider.json"
));

fn configured_descriptor() -> ProviderCapabilityDescriptor {
    serde_json::from_str(CONFIGURED_PROVIDER_JSON)
        .expect("synthetic configured capability descriptor parses")
}

fn docs_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../docs/reviews")
        .join(name)
}

#[test]
fn bundled_registry_registers_exactly_the_bundled_providers() {
    let registry = bundled_registry().expect("bundled descriptors register once");
    let report = registry.report();
    assert_eq!(report.schema_version, 1);
    assert!(report.metadata_only);
    assert_eq!(report.summary.providers, 5);
    assert_eq!(report.summary.cells, 65);
    assert_eq!(report.summary.live_qualified, 0);
    assert_eq!(report.summary.synthetic_only, 42);
    assert_eq!(report.summary.unsupported, 13);
    assert_eq!(report.summary.unknown, 10);

    let providers = report
        .providers
        .iter()
        .map(|provider| provider.plugin_id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        providers,
        [
            "example.rust-claude-harness",
            "example.rust-codex-harness",
            "example.rust-kiro-harness",
            "example.rust-opencode-harness",
            "example.rust-pi-harness",
        ]
    );
    for provider in &report.providers {
        assert_eq!(provider.origin, ProviderOrigin::Bundled);
        assert_eq!(provider.dimensions.len(), CapabilityDimension::ALL.len());
        assert!(
            provider.dimensions.iter().all(|assessment| {
                assessment.provenance != QualificationProvenance::LiveQualified
            })
        );
        // Every bundled descriptor names unsupported or unknown gaps explicitly.
        assert!(
            provider.dimensions.iter().any(|assessment| {
                assessment.provenance == QualificationProvenance::Unsupported
            })
        );
        assert!(
            provider
                .dimensions
                .iter()
                .any(|assessment| { assessment.provenance == QualificationProvenance::Unknown })
        );
        // Revision evidence is not produced by any bundled reader at this base.
        assert_eq!(
            provider
                .assessment(CapabilityDimension::RevisionEvidence)
                .unwrap()
                .provenance,
            QualificationProvenance::Unsupported
        );
        assert_eq!(
            provider
                .assessment(CapabilityDimension::BrokerCollection)
                .unwrap()
                .provenance,
            QualificationProvenance::Unknown
        );
        assert_eq!(
            provider
                .assessment(CapabilityDimension::MacosPlatform)
                .unwrap()
                .provenance,
            QualificationProvenance::Unknown
        );
    }

    let kiro = report
        .providers
        .iter()
        .find(|provider| provider.plugin_id == "example.rust-kiro-harness")
        .unwrap();
    assert_eq!(
        kiro.assessment(CapabilityDimension::Approvals)
            .unwrap()
            .limitations,
        [CapabilityLimitation::RequestsWithoutDecision]
    );
    assert_eq!(
        kiro.assessment(CapabilityDimension::Usage)
            .unwrap()
            .limitations,
        [CapabilityLimitation::CreditUsageOnly]
    );
    assert_eq!(
        kiro.assessment(CapabilityDimension::TerminalHandoff)
            .unwrap()
            .limitations,
        [
            CapabilityLimitation::LocateLinuxOnly,
            CapabilityLimitation::NoCopyResume
        ]
    );
    assert_eq!(
        kiro.assessment(CapabilityDimension::Checks)
            .unwrap()
            .provenance,
        QualificationProvenance::Unsupported
    );
    assert_eq!(
        kiro.assessment(CapabilityDimension::Edits)
            .unwrap()
            .provenance,
        QualificationProvenance::Unsupported
    );
}

#[test]
fn independent_configured_provider_uses_registration_without_branching() {
    let configured = configured_descriptor();
    assert_eq!(configured.origin, ProviderOrigin::Configured);
    let report = report_with_configured(std::slice::from_ref(&configured))
        .expect("configured descriptor registers beside bundled providers");

    assert_eq!(report.summary.providers, 6);
    assert_eq!(report.summary.cells, 78);
    assert_eq!(report.summary.live_qualified, 0);
    assert_eq!(report.summary.synthetic_only, 48);
    assert_eq!(report.summary.unsupported, 15);
    assert_eq!(report.summary.unknown, 15);

    let provider = report
        .providers
        .iter()
        .find(|provider| provider.plugin_id == configured.plugin_id)
        .expect("independent provider appears in report");
    assert_eq!(provider.origin, ProviderOrigin::Configured);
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
    assert_eq!(
        provider
            .assessment(CapabilityDimension::Approvals)
            .unwrap()
            .provenance,
        QualificationProvenance::SyntheticOnly
    );

    // Registering into a caller-owned registry uses the same path.
    let mut registry = CapabilityRegistry::new();
    register_bundled(&mut registry).unwrap();
    registry.register(configured).unwrap();
    assert_eq!(registry.report(), report);

    // The synthetic provider never names or borrows a bundled provider.
    assert!(!CONFIGURED_PROVIDER_JSON.contains("example.rust-"));
    assert!(CONFIGURED_PROVIDER_JSON.contains("fixture.capability-report.configured"));
}

#[test]
fn rendered_report_has_no_private_paths_and_keeps_synthetic_only_unqualified() {
    let report = report_with_configured(&[configured_descriptor()]).unwrap();
    let outputs = [
        report.to_json_pretty().unwrap(),
        report.render_markdown(),
        report.render_html(),
    ];
    for output in &outputs {
        for forbidden in [
            "/tmp/",
            "/home/",
            "/Users/",
            "~/.",
            "PRIVATE_",
            "config.json",
            "token=",
            "secret",
        ] {
            assert!(!output.contains(forbidden), "output leaked {forbidden}");
        }
    }
    let json = report.to_json_pretty().unwrap();
    assert!(!json.contains("\"provenance\": \"live_qualified\""));
    assert!(json.contains("\"provenance\": \"synthetic_only\""));
    assert!(json.contains("\"provenance\": \"unsupported\""));
    assert!(json.contains("\"provenance\": \"unknown\""));

    let html = report.render_html();
    assert!(html.starts_with("<!doctype html>"));
    assert!(html.contains("<style>"));
    assert!(!html.contains("<script"));
    assert!(!html.contains("<link"));
    assert!(!html.contains("href="));
    assert!(!html.contains("http://"));
    assert!(!html.contains("https://"));
    assert!(html.contains("Live-qualified cells:</strong> 0"));
}

#[test]
fn committed_local_report_matches_generated_output() {
    let report = report_with_configured(&[configured_descriptor()]).unwrap();
    let markdown_path = docs_path("2026-12-30-provider-capability-matrix.md");
    let html_path = docs_path("2026-12-30-provider-capability-matrix.html");
    let markdown =
        fs::read_to_string(&markdown_path).expect("committed capability matrix markdown");
    let html = fs::read_to_string(&html_path).expect("committed capability matrix html");
    assert_eq!(
        markdown,
        report.render_markdown(),
        "markdown report drifted from registered descriptors"
    );
    assert_eq!(
        html,
        report.render_html(),
        "html report drifted from registered descriptors"
    );

    let bundled = bundled_report().unwrap();
    assert_eq!(bundled.summary.providers, 5);
    assert_eq!(bundled.summary.live_qualified, 0);
    let providers = bundled
        .providers
        .iter()
        .map(|provider| provider.plugin_id.clone())
        .collect::<BTreeSet<_>>();
    assert_eq!(providers.len(), 5);
}
