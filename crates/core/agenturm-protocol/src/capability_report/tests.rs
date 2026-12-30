use super::*;
use serde_json::json;

fn synthetic_descriptor(plugin_id: &str) -> ProviderCapabilityDescriptor {
    ProviderCapabilityDescriptor::new(plugin_id, "Synthetic provider", ProviderOrigin::Configured)
        .with_dimension(
            CapabilityDimension::Prompts,
            QualificationProvenance::SyntheticOnly,
        )
        .with_limited_dimension(
            CapabilityDimension::Approvals,
            QualificationProvenance::SyntheticOnly,
            [CapabilityLimitation::RequestsWithoutDecision],
        )
        .with_dimension(
            CapabilityDimension::Checks,
            QualificationProvenance::Unsupported,
        )
        .with_dimension(CapabilityDimension::Usage, QualificationProvenance::Unknown)
}

#[test]
fn provenance_vocabulary_is_exact_and_defaults_to_unknown() {
    assert_eq!(
        QualificationProvenance::default(),
        QualificationProvenance::Unknown
    );
    assert_eq!(
        QualificationProvenance::ALL.map(QualificationProvenance::label),
        ["live-qualified", "synthetic-only", "unsupported", "unknown"]
    );
    assert!(QualificationProvenance::LiveQualified.is_live_qualified());
    assert!(!QualificationProvenance::SyntheticOnly.is_live_qualified());
    assert!(QualificationProvenance::SyntheticOnly.is_demonstrated());
    assert!(!QualificationProvenance::Unsupported.is_demonstrated());
    assert!(!QualificationProvenance::Unknown.is_demonstrated());
    assert_eq!(
        serde_json::to_string(&QualificationProvenance::LiveQualified).unwrap(),
        "\"live_qualified\""
    );
    assert_eq!(
        serde_json::to_string(&QualificationProvenance::SyntheticOnly).unwrap(),
        "\"synthetic_only\""
    );
    assert_eq!(
        serde_json::to_string(&QualificationProvenance::Unsupported).unwrap(),
        "\"unsupported\""
    );
    assert_eq!(
        serde_json::to_string(&QualificationProvenance::Unknown).unwrap(),
        "\"unknown\""
    );
}

#[test]
fn dimension_and_limitation_vocabularies_are_complete_and_unique() {
    assert_eq!(CapabilityDimension::ALL.len(), MAX_DIMENSION_ASSESSMENTS);
    assert_eq!(EVIDENCE_DIMENSIONS.len(), 9);
    assert_eq!(CONTEXT_DIMENSIONS.len(), 4);
    let mut all = BTreeSet::new();
    for dimension in EVIDENCE_DIMENSIONS.into_iter().chain(CONTEXT_DIMENSIONS) {
        assert!(all.insert(dimension), "duplicate dimension {dimension:?}");
        assert!(CapabilityDimension::ALL.contains(&dimension));
        assert!(!dimension.label().is_empty());
        assert!(!dimension.description().is_empty());
    }
    assert_eq!(all.len(), CapabilityDimension::ALL.len());
    for limitation in [
        CapabilityLimitation::RequestsWithoutDecision,
        CapabilityLimitation::CreditUsageOnly,
        CapabilityLimitation::RelationshipOnly,
        CapabilityLimitation::LocateLinuxOnly,
        CapabilityLimitation::NoCopyResume,
    ] {
        assert!(!limitation.label().is_empty());
        assert!(!limitation.description().is_empty());
    }
}

#[test]
fn missing_dimensions_become_explicit_unknown_and_unsupported_stays_explicit() {
    let mut registry = CapabilityRegistry::new();
    registry
        .register(synthetic_descriptor("fixture.synthetic-provider"))
        .unwrap();
    let report = registry.report();
    assert_eq!(report.schema_version, CAPABILITY_REPORT_VERSION);
    assert!(report.metadata_only);
    assert_eq!(report.providers.len(), 1);
    assert_eq!(report.summary.providers, 1);
    assert_eq!(report.summary.cells, MAX_DIMENSION_ASSESSMENTS);
    assert_eq!(report.summary.live_qualified, 0);
    assert_eq!(report.summary.synthetic_only, 2);
    assert_eq!(report.summary.unsupported, 1);
    assert_eq!(report.summary.unknown, MAX_DIMENSION_ASSESSMENTS - 3);

    let provider = &report.providers[0];
    assert_eq!(provider.plugin_id, "fixture.synthetic-provider");
    assert_eq!(provider.origin, ProviderOrigin::Configured);
    assert_eq!(
        provider
            .dimensions
            .iter()
            .map(|assessment| assessment.dimension)
            .collect::<Vec<_>>(),
        CapabilityDimension::ALL
    );
    let provenance = |dimension| {
        provider
            .assessment(dimension)
            .expect("report has every dimension")
            .provenance
    };
    assert_eq!(
        provenance(CapabilityDimension::Prompts),
        QualificationProvenance::SyntheticOnly
    );
    assert_eq!(
        provenance(CapabilityDimension::Checks),
        QualificationProvenance::Unsupported
    );
    assert_eq!(
        provenance(CapabilityDimension::Usage),
        QualificationProvenance::Unknown
    );
    // An omitted dimension is unknown, never silently synthetic or live.
    assert_eq!(
        provenance(CapabilityDimension::RevisionEvidence),
        QualificationProvenance::Unknown
    );
    assert_eq!(
        provenance(CapabilityDimension::TerminalHandoff),
        QualificationProvenance::Unknown
    );
    assert!(
        provider
            .dimensions
            .iter()
            .all(|assessment| { assessment.provenance != QualificationProvenance::LiveQualified })
    );
}

#[test]
fn report_orders_providers_and_limitations_deterministically() {
    let mut registry = CapabilityRegistry::new();
    registry
        .register(synthetic_descriptor("fixture.z-provider"))
        .unwrap();
    let mut alpha = ProviderCapabilityDescriptor::new(
        "fixture.a-provider",
        "Alpha provider",
        ProviderOrigin::Bundled,
    )
    .with_limited_dimension(
        CapabilityDimension::TerminalHandoff,
        QualificationProvenance::SyntheticOnly,
        [
            CapabilityLimitation::NoCopyResume,
            CapabilityLimitation::LocateLinuxOnly,
        ],
    );
    alpha.dimensions.push(DimensionAssessment::new(
        CapabilityDimension::Prompts,
        QualificationProvenance::SyntheticOnly,
    ));
    registry.register(alpha).unwrap();

    let report = registry.report();
    assert_eq!(
        report
            .providers
            .iter()
            .map(|provider| provider.plugin_id.as_str())
            .collect::<Vec<_>>(),
        ["fixture.a-provider", "fixture.z-provider"]
    );
    let handoff = report.providers[0]
        .assessment(CapabilityDimension::TerminalHandoff)
        .unwrap();
    assert_eq!(
        handoff.limitations,
        [
            CapabilityLimitation::LocateLinuxOnly,
            CapabilityLimitation::NoCopyResume
        ]
    );
    let encoded = report.to_json_pretty().unwrap();
    let decoded: CapabilityReport = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, report);
    assert_eq!(report.to_json_pretty().unwrap(), encoded);
}

#[test]
fn registration_rejects_invalid_or_unbounded_descriptors_without_echoing_values() {
    let mut registry = CapabilityRegistry::new();
    let valid = synthetic_descriptor("fixture.valid-provider");
    assert!(registry.register(valid.clone()).is_ok());
    assert_eq!(
        registry.register(valid.clone()).unwrap_err(),
        CapabilityRegistrationError::DuplicateProvider
    );

    for invalid_id in [
        "",
        "Upper",
        "has space",
        "/private/operator/config.json",
        "../escape",
        "two..dots",
        "trailing-",
        &"a".repeat(MAX_PROVIDER_ID_BYTES + 1),
    ] {
        let error = registry
            .register(synthetic_descriptor(invalid_id))
            .unwrap_err();
        assert_eq!(error, CapabilityRegistrationError::InvalidProviderId);
        if !invalid_id.is_empty() {
            assert!(!error.to_string().contains(invalid_id));
        }
        assert!(!error.to_string().contains("private"));
    }

    for invalid_name in [
        "",
        " leading",
        "trailing ",
        "Path/Name",
        "C:\\Users\\operator",
        "two..dots",
        "line\nbreak",
        "pipe|name",
        "html<script>",
        &"n".repeat(MAX_DISPLAY_NAME_BYTES + 1),
    ] {
        let descriptor = ProviderCapabilityDescriptor::new(
            "fixture.display-name",
            invalid_name,
            ProviderOrigin::Configured,
        );
        let error = registry.register(descriptor).unwrap_err();
        assert_eq!(error, CapabilityRegistrationError::InvalidDisplayName);
        assert!(!error.to_string().contains("operator"));
        assert!(!error.to_string().contains("script"));
    }

    let duplicate_dimension = ProviderCapabilityDescriptor::new(
        "fixture.duplicate-dimension",
        "Duplicate dimension",
        ProviderOrigin::Configured,
    )
    .with_dimension(
        CapabilityDimension::Prompts,
        QualificationProvenance::SyntheticOnly,
    )
    .with_dimension(
        CapabilityDimension::Prompts,
        QualificationProvenance::Unsupported,
    );
    assert_eq!(
        registry.register(duplicate_dimension).unwrap_err(),
        CapabilityRegistrationError::DuplicateDimension
    );

    let duplicate_limitation = ProviderCapabilityDescriptor::new(
        "fixture.duplicate-limitation",
        "Duplicate limitation",
        ProviderOrigin::Configured,
    )
    .with_limited_dimension(
        CapabilityDimension::TerminalHandoff,
        QualificationProvenance::SyntheticOnly,
        [
            CapabilityLimitation::LocateLinuxOnly,
            CapabilityLimitation::LocateLinuxOnly,
        ],
    );
    assert_eq!(
        registry.register(duplicate_limitation).unwrap_err(),
        CapabilityRegistrationError::DuplicateLimitation
    );

    let limitation_without_demonstration = ProviderCapabilityDescriptor::new(
        "fixture.unsupported-limitation",
        "Unsupported limitation",
        ProviderOrigin::Configured,
    )
    .with_limited_dimension(
        CapabilityDimension::Prompts,
        QualificationProvenance::Unknown,
        [CapabilityLimitation::LocateLinuxOnly],
    );
    assert_eq!(
        registry
            .register(limitation_without_demonstration)
            .unwrap_err(),
        CapabilityRegistrationError::LimitationRequiresDemonstratedProvenance
    );

    let mut too_many = ProviderCapabilityDescriptor::new(
        "fixture.too-many-dimensions",
        "Too many dimensions",
        ProviderOrigin::Configured,
    );
    for _ in 0..=MAX_DIMENSION_ASSESSMENTS {
        too_many.dimensions.push(DimensionAssessment::new(
            CapabilityDimension::Prompts,
            QualificationProvenance::Unknown,
        ));
    }
    assert_eq!(
        registry.register(too_many).unwrap_err(),
        CapabilityRegistrationError::TooManyDimensions
    );
}

#[test]
fn registry_capacity_is_bounded() {
    let mut registry = CapabilityRegistry::new();
    for index in 0..MAX_CAPABILITY_PROVIDERS {
        registry
            .register(ProviderCapabilityDescriptor::new(
                format!("fixture.provider-{index}"),
                format!("Provider {index}"),
                ProviderOrigin::Configured,
            ))
            .unwrap();
    }
    assert_eq!(
        registry
            .register(ProviderCapabilityDescriptor::new(
                "fixture.overflow",
                "Overflow",
                ProviderOrigin::Configured,
            ))
            .unwrap_err(),
        CapabilityRegistrationError::RegistryFull
    );
    assert_eq!(registry.len(), MAX_CAPABILITY_PROVIDERS);
    assert!(!registry.is_empty());
}

#[test]
fn descriptor_deserialization_rejects_unknown_fields_and_private_sentinels() {
    let base = json!({
        "plugin_id": "fixture.deserialized",
        "display_name": "Synthetic provider",
        "origin": "bundled",
        "dimensions": [
            {"dimension": "prompts", "provenance": "synthetic_only"}
        ]
    });
    let descriptor: ProviderCapabilityDescriptor = serde_json::from_value(base.clone()).unwrap();
    assert_eq!(descriptor.plugin_id, "fixture.deserialized");

    for (field, sentinel) in [
        ("raw_path", "/tmp/PRIVATE_PATH_SENTINEL"),
        ("config", "PRIVATE_CONFIG_SENTINEL"),
        ("prompt", "PRIVATE_PROMPT_SENTINEL"),
        ("payload", "PRIVATE_PAYLOAD_SENTINEL"),
    ] {
        let mut with_unknown = base.clone();
        with_unknown
            .as_object_mut()
            .unwrap()
            .insert(field.into(), json!(sentinel));
        let error =
            serde_json::from_value::<ProviderCapabilityDescriptor>(with_unknown).unwrap_err();
        assert!(!error.to_string().contains(sentinel));
    }

    let mut nested = base;
    nested["dimensions"][0]
        .as_object_mut()
        .unwrap()
        .insert("raw_path".into(), json!("/private/operator/source"));
    let error = serde_json::from_value::<ProviderCapabilityDescriptor>(nested).unwrap_err();
    assert!(!error.to_string().contains("private/operator"));
}

#[test]
fn synthetic_only_report_never_renders_as_live_qualified_and_spells_out_gaps() {
    let mut registry = CapabilityRegistry::new();
    registry
        .register(synthetic_descriptor("fixture.synthetic-provider"))
        .unwrap();
    let report = registry.report();
    assert_eq!(report.summary.live_qualified, 0);

    let json = report.to_json_pretty().unwrap();
    assert!(json.contains("\"metadata_only\": true"));
    assert!(json.contains("\"provenance\": \"synthetic_only\""));
    assert!(json.contains("\"provenance\": \"unsupported\""));
    assert!(json.contains("\"provenance\": \"unknown\""));
    assert!(!json.contains("\"provenance\": \"live_qualified\""));

    let markdown = report.render_markdown();
    assert!(markdown.contains("**Live-qualified cells:** 0"));
    assert!(markdown.contains("| `synthetic-only` |"));
    assert!(markdown.contains("| `unsupported` |"));
    assert!(markdown.contains("| `unknown` |"));
    assert!(markdown.contains("| `synthetic-only` | 2 |"));
    assert!(markdown.contains("| `unsupported` | 1 |"));
    assert!(markdown.contains("Requests without decision"));
    assert!(markdown.contains("Revision evidence"));
    assert!(markdown.contains("Terminal handoff"));

    let html = report.render_html();
    assert!(html.starts_with("<!doctype html>"));
    assert!(html.contains("<strong>Live-qualified cells:</strong> 0"));
    assert!(html.contains("<code>synthetic-only</code>"));
    assert!(html.contains("<code>unsupported</code>"));
    assert!(html.contains("<code>unknown</code>"));
    assert!(html.contains("Revision evidence"));
    assert!(!html.contains("<script"));
    assert!(!html.contains("<link"));
    assert!(!html.contains("href="));
    assert!(!html.contains("http://"));
    assert!(!html.contains("https://"));
}

#[test]
fn report_output_contains_no_private_paths_or_configuration() {
    let mut registry = CapabilityRegistry::new();
    registry
        .register(synthetic_descriptor("fixture.private-canary"))
        .unwrap();
    let report = registry.report();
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
}
