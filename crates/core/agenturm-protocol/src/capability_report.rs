//! Source-qualified provider capability descriptors and a deterministic local
//! metadata-only report.
//!
//! Descriptors carry only a bounded provider plugin id, a bounded display name,
//! an origin and per-dimension qualification provenance. Registration and
//! reporting never probe installations, read files, inspect environments or
//! accept paths, configuration or provider content. A synthetic-only path can
//! never become live-qualified through this module: the provenance is stored
//! verbatim from the registered descriptor, and omitted dimensions become
//! explicit `unknown` cells.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fmt::Write as _;

pub const CAPABILITY_REPORT_VERSION: u16 = 1;
pub const MAX_PROVIDER_ID_BYTES: usize = 96;
pub const MAX_DISPLAY_NAME_BYTES: usize = 64;
pub const MAX_CAPABILITY_PROVIDERS: usize = 64;
pub const MAX_DIMENSION_ASSESSMENTS: usize = 13;
pub const MAX_CELL_LIMITATIONS: usize = 4;

/// One capability or operating dimension recorded for a provider descriptor.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityDimension {
    Prompts,
    Checks,
    Edits,
    Errors,
    Approvals,
    Workers,
    Usage,
    RevisionEvidence,
    TerminalHandoff,
    LocalCollection,
    BrokerCollection,
    LinuxPlatform,
    MacosPlatform,
}

/// Evidence-focused capability dimensions in display and serialization order.
pub const EVIDENCE_DIMENSIONS: [CapabilityDimension; 9] = [
    CapabilityDimension::Prompts,
    CapabilityDimension::Checks,
    CapabilityDimension::Edits,
    CapabilityDimension::Errors,
    CapabilityDimension::Approvals,
    CapabilityDimension::Workers,
    CapabilityDimension::Usage,
    CapabilityDimension::RevisionEvidence,
    CapabilityDimension::TerminalHandoff,
];

/// Transport and platform dimensions shown separately from evidence classes.
pub const CONTEXT_DIMENSIONS: [CapabilityDimension; 4] = [
    CapabilityDimension::LocalCollection,
    CapabilityDimension::BrokerCollection,
    CapabilityDimension::LinuxPlatform,
    CapabilityDimension::MacosPlatform,
];

impl CapabilityDimension {
    pub const ALL: [Self; MAX_DIMENSION_ASSESSMENTS] = [
        Self::Prompts,
        Self::Checks,
        Self::Edits,
        Self::Errors,
        Self::Approvals,
        Self::Workers,
        Self::Usage,
        Self::RevisionEvidence,
        Self::TerminalHandoff,
        Self::LocalCollection,
        Self::BrokerCollection,
        Self::LinuxPlatform,
        Self::MacosPlatform,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Prompts => "Prompts",
            Self::Checks => "Checks",
            Self::Edits => "Edits",
            Self::Errors => "Errors",
            Self::Approvals => "Approvals",
            Self::Workers => "Workers",
            Self::Usage => "Usage",
            Self::RevisionEvidence => "Revision evidence",
            Self::TerminalHandoff => "Terminal handoff",
            Self::LocalCollection => "Local collection",
            Self::BrokerCollection => "Broker collection",
            Self::LinuxPlatform => "Linux platform",
            Self::MacosPlatform => "macOS platform",
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::Prompts => "User prompt references or verified prompt text",
            Self::Checks => "Typed check outcomes",
            Self::Edits => "Reported file edit or file change metadata",
            Self::Errors => "Recorded failures, errors or diagnostic metadata",
            Self::Approvals => "Native approval or input requests and explicit decisions",
            Self::Workers => "Delegated worker identity and recorded parent links",
            Self::Usage => "Recorded token, credit or reported-cost usage",
            Self::RevisionEvidence => "Artifact revision observations and exact links",
            Self::TerminalHandoff => "Verified native terminal locate or copy-resume handoff",
            Self::LocalCollection => "Local configured collection and admission",
            Self::BrokerCollection => "Broker collection and admission",
            Self::LinuxPlatform => "Linux platform support recorded by fixtures or descriptors",
            Self::MacosPlatform => "macOS platform support recorded by fixtures or descriptors",
        }
    }
}

/// Qualification provenance for one dimension cell.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QualificationProvenance {
    /// Explicit live qualification recorded for this exact dimension.
    LiveQualified,
    /// Exercised only against synthetic descriptors or fixtures.
    SyntheticOnly,
    /// The registered provider descriptor explicitly does not provide it.
    Unsupported,
    /// Not established by the registered descriptor.
    #[default]
    Unknown,
}

impl QualificationProvenance {
    pub const ALL: [Self; 4] = [
        Self::LiveQualified,
        Self::SyntheticOnly,
        Self::Unsupported,
        Self::Unknown,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::LiveQualified => "live-qualified",
            Self::SyntheticOnly => "synthetic-only",
            Self::Unsupported => "unsupported",
            Self::Unknown => "unknown",
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::LiveQualified => {
                "Explicit live qualification recorded for this dimension; never inferred from synthetic fixtures"
            }
            Self::SyntheticOnly => {
                "Exercised only with synthetic fixtures or descriptors; not live qualification"
            }
            Self::Unsupported => "Registered descriptor explicitly does not provide this dimension",
            Self::Unknown => "Not established by the registered descriptor",
        }
    }

    pub const fn is_live_qualified(self) -> bool {
        matches!(self, Self::LiveQualified)
    }

    pub const fn is_demonstrated(self) -> bool {
        matches!(self, Self::LiveQualified | Self::SyntheticOnly)
    }
}

/// Closed, metadata-only limitation notes for a demonstrated cell.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CapabilityLimitation {
    RequestsWithoutDecision,
    CreditUsageOnly,
    RelationshipOnly,
    LocateLinuxOnly,
    NoCopyResume,
}

impl CapabilityLimitation {
    pub const fn label(self) -> &'static str {
        match self {
            Self::RequestsWithoutDecision => "Requests without decision",
            Self::CreditUsageOnly => "Credit usage only",
            Self::RelationshipOnly => "Relationship only",
            Self::LocateLinuxOnly => "Locate requires Linux",
            Self::NoCopyResume => "No copy-resume command",
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::RequestsWithoutDecision => {
                "Requests or closures are recorded, but no explicit decision is captured"
            }
            Self::CreditUsageOnly => "Records credit usage only; token usage is not captured",
            Self::RelationshipOnly => {
                "Worker relationship or identity only; spawn and launch facts are not captured"
            }
            Self::LocateLinuxOnly => "Verified live terminal locate is available on Linux only",
            Self::NoCopyResume => "No verified native resume command is offered for copy fallback",
        }
    }
}

/// Where a registered provider descriptor came from.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderOrigin {
    Bundled,
    Configured,
}

impl ProviderOrigin {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Bundled => "bundled",
            Self::Configured => "configured",
        }
    }
}

/// One dimension cell in a provider descriptor or rendered report.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DimensionAssessment {
    pub dimension: CapabilityDimension,
    pub provenance: QualificationProvenance,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub limitations: Vec<CapabilityLimitation>,
}

impl DimensionAssessment {
    pub fn new(dimension: CapabilityDimension, provenance: QualificationProvenance) -> Self {
        Self {
            dimension,
            provenance,
            limitations: Vec::new(),
        }
    }

    pub fn with_limitations(
        mut self,
        limitations: impl IntoIterator<Item = CapabilityLimitation>,
    ) -> Self {
        self.limitations = limitations.into_iter().collect();
        self
    }
}

/// Bounded metadata-only descriptor registered for one provider.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderCapabilityDescriptor {
    pub plugin_id: String,
    pub display_name: String,
    pub origin: ProviderOrigin,
    #[serde(default)]
    pub dimensions: Vec<DimensionAssessment>,
}

impl ProviderCapabilityDescriptor {
    pub fn new(
        plugin_id: impl Into<String>,
        display_name: impl Into<String>,
        origin: ProviderOrigin,
    ) -> Self {
        Self {
            plugin_id: plugin_id.into(),
            display_name: display_name.into(),
            origin,
            dimensions: Vec::new(),
        }
    }

    pub fn with_dimension(
        mut self,
        dimension: CapabilityDimension,
        provenance: QualificationProvenance,
    ) -> Self {
        self.dimensions
            .push(DimensionAssessment::new(dimension, provenance));
        self
    }

    pub fn with_limited_dimension(
        mut self,
        dimension: CapabilityDimension,
        provenance: QualificationProvenance,
        limitations: impl IntoIterator<Item = CapabilityLimitation>,
    ) -> Self {
        self.dimensions
            .push(DimensionAssessment::new(dimension, provenance).with_limitations(limitations));
        self
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CapabilityRegistrationError {
    InvalidProviderId,
    InvalidDisplayName,
    TooManyDimensions,
    DuplicateDimension,
    TooManyLimitations,
    DuplicateLimitation,
    LimitationRequiresDemonstratedProvenance,
    DuplicateProvider,
    RegistryFull,
}

impl fmt::Display for CapabilityRegistrationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidProviderId => "invalid capability provider id",
            Self::InvalidDisplayName => "invalid capability provider display name",
            Self::TooManyDimensions => "too many capability dimension assessments",
            Self::DuplicateDimension => "duplicate capability dimension assessment",
            Self::TooManyLimitations => "too many capability cell limitations",
            Self::DuplicateLimitation => "duplicate capability cell limitation",
            Self::LimitationRequiresDemonstratedProvenance => {
                "capability limitation requires demonstrated provenance"
            }
            Self::DuplicateProvider => "capability provider is already registered",
            Self::RegistryFull => "capability registry limit reached",
        })
    }
}

impl std::error::Error for CapabilityRegistrationError {}

fn valid_provider_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_PROVIDER_ID_BYTES
        && value.as_bytes()[0].is_ascii_lowercase()
        && value
            .as_bytes()
            .last()
            .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"._-".contains(&byte)
        })
        && !value.contains("..")
}

fn valid_display_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_DISPLAY_NAME_BYTES
        && !value.starts_with(' ')
        && !value.ends_with(' ')
        && !value.contains("..")
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b' ' | b'.' | b'_' | b'-' | b'+' | b'(' | b')')
        })
}

fn validate_descriptor(
    descriptor: &ProviderCapabilityDescriptor,
) -> Result<(), CapabilityRegistrationError> {
    if !valid_provider_id(&descriptor.plugin_id) {
        return Err(CapabilityRegistrationError::InvalidProviderId);
    }
    if !valid_display_name(&descriptor.display_name) {
        return Err(CapabilityRegistrationError::InvalidDisplayName);
    }
    if descriptor.dimensions.len() > MAX_DIMENSION_ASSESSMENTS {
        return Err(CapabilityRegistrationError::TooManyDimensions);
    }
    let mut seen_dimensions = BTreeSet::new();
    for assessment in &descriptor.dimensions {
        if !seen_dimensions.insert(assessment.dimension) {
            return Err(CapabilityRegistrationError::DuplicateDimension);
        }
        if assessment.limitations.len() > MAX_CELL_LIMITATIONS {
            return Err(CapabilityRegistrationError::TooManyLimitations);
        }
        let mut seen_limitations = BTreeSet::new();
        for limitation in &assessment.limitations {
            if !seen_limitations.insert(*limitation) {
                return Err(CapabilityRegistrationError::DuplicateLimitation);
            }
        }
        if !assessment.limitations.is_empty() && !assessment.provenance.is_demonstrated() {
            return Err(CapabilityRegistrationError::LimitationRequiresDemonstratedProvenance);
        }
    }
    Ok(())
}

/// Provider-neutral capability descriptor registry.
#[derive(Clone, Debug, Default)]
pub struct CapabilityRegistry {
    providers: BTreeMap<String, ProviderCapabilityDescriptor>,
}

impl CapabilityRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        &mut self,
        descriptor: ProviderCapabilityDescriptor,
    ) -> Result<(), CapabilityRegistrationError> {
        validate_descriptor(&descriptor)?;
        if self.providers.contains_key(&descriptor.plugin_id) {
            return Err(CapabilityRegistrationError::DuplicateProvider);
        }
        if self.providers.len() >= MAX_CAPABILITY_PROVIDERS {
            return Err(CapabilityRegistrationError::RegistryFull);
        }
        self.providers
            .insert(descriptor.plugin_id.clone(), descriptor);
        Ok(())
    }

    pub fn provider(&self, plugin_id: &str) -> Option<&ProviderCapabilityDescriptor> {
        self.providers.get(plugin_id)
    }

    pub fn len(&self) -> usize {
        self.providers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.providers.is_empty()
    }

    /// Builds a deterministic report. Missing dimensions become explicit
    /// `unknown` cells instead of being omitted or promoted.
    pub fn report(&self) -> CapabilityReport {
        let mut providers = Vec::with_capacity(self.providers.len());
        let mut summary = CapabilitySummary {
            providers: self.providers.len(),
            cells: 0,
            live_qualified: 0,
            synthetic_only: 0,
            unsupported: 0,
            unknown: 0,
        };
        for descriptor in self.providers.values() {
            let mut dimensions = Vec::with_capacity(CapabilityDimension::ALL.len());
            for dimension in CapabilityDimension::ALL {
                let mut assessment = descriptor
                    .dimensions
                    .iter()
                    .find(|assessment| assessment.dimension == dimension)
                    .cloned()
                    .unwrap_or_else(|| {
                        DimensionAssessment::new(dimension, QualificationProvenance::Unknown)
                    });
                assessment.limitations.sort();
                summary.cells += 1;
                match assessment.provenance {
                    QualificationProvenance::LiveQualified => summary.live_qualified += 1,
                    QualificationProvenance::SyntheticOnly => summary.synthetic_only += 1,
                    QualificationProvenance::Unsupported => summary.unsupported += 1,
                    QualificationProvenance::Unknown => summary.unknown += 1,
                }
                dimensions.push(assessment);
            }
            providers.push(ProviderCapabilityReport {
                plugin_id: descriptor.plugin_id.clone(),
                display_name: descriptor.display_name.clone(),
                origin: descriptor.origin,
                dimensions,
            });
        }
        CapabilityReport {
            schema_version: CAPABILITY_REPORT_VERSION,
            metadata_only: true,
            summary,
            providers,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilitySummary {
    pub providers: usize,
    pub cells: usize,
    pub live_qualified: usize,
    pub synthetic_only: usize,
    pub unsupported: usize,
    pub unknown: usize,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderCapabilityReport {
    pub plugin_id: String,
    pub display_name: String,
    pub origin: ProviderOrigin,
    pub dimensions: Vec<DimensionAssessment>,
}

impl ProviderCapabilityReport {
    pub fn assessment(&self, dimension: CapabilityDimension) -> Option<&DimensionAssessment> {
        self.dimensions
            .iter()
            .find(|assessment| assessment.dimension == dimension)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityReport {
    pub schema_version: u16,
    pub metadata_only: bool,
    pub summary: CapabilitySummary,
    pub providers: Vec<ProviderCapabilityReport>,
}

impl CapabilityReport {
    pub fn to_json_pretty(&self) -> Result<String, String> {
        let mut output = serde_json::to_string_pretty(self)
            .map_err(|error| format!("encode capability report failed: {error}"))?;
        output.push('\n');
        Ok(output)
    }

    pub fn render_markdown(&self) -> String {
        let mut output = String::new();
        output.push_str("# Agenturm provider evidence capability matrix\n\n");
        let _ = writeln!(
            output,
            "**Schema:** `agenturm-capability-matrix/{}` · **Providers:** {} · **Cells:** {} · **Live-qualified cells:** {}",
            self.schema_version,
            self.summary.providers,
            self.summary.cells,
            self.summary.live_qualified
        );
        output.push_str(
            "\n**Scope:** registered provider descriptors only. This report is metadata only: it does not probe provider installations, run adapters, or read operator configuration. `synthetic-only` is never `live-qualified`.\n\n",
        );

        output.push_str("## Qualification provenance\n\n");
        output.push_str("| Provenance | Meaning |\n| --- | --- |\n");
        for provenance in QualificationProvenance::ALL {
            let _ = writeln!(
                output,
                "| `{}` | {} |",
                provenance.label(),
                provenance.description()
            );
        }

        output.push_str("\n## Summary\n\n");
        output.push_str("| Provenance | Cells |\n| --- | ---: |\n");
        let _ = writeln!(
            output,
            "| `live-qualified` | {} |",
            self.summary.live_qualified
        );
        let _ = writeln!(
            output,
            "| `synthetic-only` | {} |",
            self.summary.synthetic_only
        );
        let _ = writeln!(output, "| `unsupported` | {} |", self.summary.unsupported);
        let _ = writeln!(output, "| `unknown` | {} |", self.summary.unknown);

        output.push_str("\n## Evidence capabilities\n\n");
        output.push_str("| Provider | Origin |");
        for dimension in EVIDENCE_DIMENSIONS {
            let _ = write!(output, " {} |", dimension.label());
        }
        output.push('\n');
        output.push_str("| --- | --- |");
        for _ in EVIDENCE_DIMENSIONS {
            output.push_str(" --- |");
        }
        output.push('\n');
        for provider in &self.providers {
            let _ = write!(
                output,
                "| {} (`{}`) | {} |",
                provider.display_name,
                provider.plugin_id,
                provider.origin.label()
            );
            for dimension in EVIDENCE_DIMENSIONS {
                let assessment = provider
                    .assessment(dimension)
                    .expect("report provides every dimension");
                let _ = write!(output, " `{}` |", assessment.provenance.label());
            }
            output.push('\n');
        }

        output.push_str("\n## Transport and platform\n\n");
        output.push_str("| Provider | Origin |");
        for dimension in CONTEXT_DIMENSIONS {
            let _ = write!(output, " {} |", dimension.label());
        }
        output.push('\n');
        output.push_str("| --- | --- |");
        for _ in CONTEXT_DIMENSIONS {
            output.push_str(" --- |");
        }
        output.push('\n');
        for provider in &self.providers {
            let _ = write!(
                output,
                "| {} (`{}`) | {} |",
                provider.display_name,
                provider.plugin_id,
                provider.origin.label()
            );
            for dimension in CONTEXT_DIMENSIONS {
                let assessment = provider
                    .assessment(dimension)
                    .expect("report provides every dimension");
                let _ = write!(output, " `{}` |", assessment.provenance.label());
            }
            output.push('\n');
        }

        output.push_str("\n## Recorded limitations\n\n");
        output.push_str("| Provider | Dimension | Limitation | Meaning |\n");
        output.push_str("| --- | --- | --- | --- |\n");
        for provider in &self.providers {
            for assessment in &provider.dimensions {
                for limitation in &assessment.limitations {
                    let _ = writeln!(
                        output,
                        "| {} (`{}`) | {} | {} | {} |",
                        provider.display_name,
                        provider.plugin_id,
                        assessment.dimension.label(),
                        limitation.label(),
                        limitation.description()
                    );
                }
            }
        }
        output.push_str(
            "\nDescriptors describe registered reader capability at this repository revision. `unsupported` means the registered descriptor does not implement that evidence class; it is not a claim about every possible provider output.\n",
        );
        output
    }

    pub fn render_html(&self) -> String {
        let mut output = String::new();
        output.push_str(
            "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>Agenturm provider evidence capability matrix</title>\n<style>\n:root { color-scheme: light dark; font: 1rem/1.5 system-ui, sans-serif; }\nbody { margin: 2rem auto; padding: 0 1rem 2rem; max-width: 72rem; }\ncode { overflow-wrap: anywhere; }\n.table-wrap { overflow-x: auto; margin: 1rem 0; }\ntable { border-collapse: collapse; width: 100%; }\nth, td { padding: .45rem .6rem; border-bottom: 1px solid GrayText; text-align: left; vertical-align: top; }\nth { white-space: nowrap; }\ntd { white-space: nowrap; }\ntd:last-child { white-space: normal; }\n</style>\n</head>\n<body>\n<main>\n",
        );
        output.push_str("<h1>Agenturm provider evidence capability matrix</h1>\n");
        let _ = writeln!(
            output,
            "<p><strong>Schema:</strong> <code>agenturm-capability-matrix/{}</code> · <strong>Providers:</strong> {} · <strong>Cells:</strong> {} · <strong>Live-qualified cells:</strong> {}</p>",
            escape_html(&self.schema_version.to_string()),
            self.summary.providers,
            self.summary.cells,
            self.summary.live_qualified
        );
        output.push_str(
            "<p><strong>Scope:</strong> registered provider descriptors only. This report is metadata only: it does not probe provider installations, run adapters, or read operator configuration. <code>synthetic-only</code> is never <code>live-qualified</code>.</p>\n",
        );

        output.push_str("<h2>Qualification provenance</h2>\n<div class=\"table-wrap\">\n<table>\n<thead><tr><th scope=\"col\">Provenance</th><th scope=\"col\">Meaning</th></tr></thead>\n<tbody>\n");
        for provenance in QualificationProvenance::ALL {
            let _ = writeln!(
                output,
                "<tr><td><code>{}</code></td><td>{}</td></tr>",
                escape_html(provenance.label()),
                escape_html(provenance.description())
            );
        }
        output.push_str("</tbody>\n</table>\n</div>\n");

        output.push_str("<h2>Summary</h2>\n<div class=\"table-wrap\">\n<table>\n<thead><tr><th scope=\"col\">Provenance</th><th scope=\"col\">Cells</th></tr></thead>\n<tbody>\n");
        for (label, count) in [
            ("live-qualified", self.summary.live_qualified),
            ("synthetic-only", self.summary.synthetic_only),
            ("unsupported", self.summary.unsupported),
            ("unknown", self.summary.unknown),
        ] {
            let _ = writeln!(
                output,
                "<tr><td><code>{label}</code></td><td>{count}</td></tr>"
            );
        }
        output.push_str("</tbody>\n</table>\n</div>\n");

        output.push_str("<h2>Evidence capabilities</h2>\n<div class=\"table-wrap\">\n<table>\n<thead><tr><th scope=\"col\">Provider</th><th scope=\"col\">Origin</th>");
        for dimension in EVIDENCE_DIMENSIONS {
            let _ = write!(
                output,
                "<th scope=\"col\">{}</th>",
                escape_html(dimension.label())
            );
        }
        output.push_str("</tr></thead>\n<tbody>\n");
        for provider in &self.providers {
            output.push_str("<tr>");
            write_provider_cell(&mut output, provider);
            let _ = writeln!(output, "<td>{}</td>", escape_html(provider.origin.label()));
            for dimension in EVIDENCE_DIMENSIONS {
                let assessment = provider
                    .assessment(dimension)
                    .expect("report provides every dimension");
                let _ = writeln!(
                    output,
                    "<td><code>{}</code></td>",
                    escape_html(assessment.provenance.label())
                );
            }
            output.push_str("</tr>\n");
        }
        output.push_str("</tbody>\n</table>\n</div>\n");

        output.push_str("<h2>Transport and platform</h2>\n<div class=\"table-wrap\">\n<table>\n<thead><tr><th scope=\"col\">Provider</th><th scope=\"col\">Origin</th>");
        for dimension in CONTEXT_DIMENSIONS {
            let _ = write!(
                output,
                "<th scope=\"col\">{}</th>",
                escape_html(dimension.label())
            );
        }
        output.push_str("</tr></thead>\n<tbody>\n");
        for provider in &self.providers {
            output.push_str("<tr>");
            write_provider_cell(&mut output, provider);
            let _ = writeln!(output, "<td>{}</td>", escape_html(provider.origin.label()));
            for dimension in CONTEXT_DIMENSIONS {
                let assessment = provider
                    .assessment(dimension)
                    .expect("report provides every dimension");
                let _ = writeln!(
                    output,
                    "<td><code>{}</code></td>",
                    escape_html(assessment.provenance.label())
                );
            }
            output.push_str("</tr>\n");
        }
        output.push_str("</tbody>\n</table>\n</div>\n");

        output.push_str("<h2>Recorded limitations</h2>\n<div class=\"table-wrap\">\n<table>\n<thead><tr><th scope=\"col\">Provider</th><th scope=\"col\">Dimension</th><th scope=\"col\">Limitation</th><th scope=\"col\">Meaning</th></tr></thead>\n<tbody>\n");
        for provider in &self.providers {
            for assessment in &provider.dimensions {
                for limitation in &assessment.limitations {
                    let _ = writeln!(
                        output,
                        "<tr><td>{} (<code>{}</code>)</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                        escape_html(&provider.display_name),
                        escape_html(&provider.plugin_id),
                        escape_html(assessment.dimension.label()),
                        escape_html(limitation.label()),
                        escape_html(limitation.description())
                    );
                }
            }
        }
        output.push_str("</tbody>\n</table>\n</div>\n");
        output.push_str(
            "<p>Descriptors describe registered reader capability at this repository revision. <code>unsupported</code> means the registered descriptor does not implement that evidence class; it is not a claim about every possible provider output.</p>\n</main>\n</body>\n</html>\n",
        );
        output
    }
}

fn write_provider_cell(output: &mut String, provider: &ProviderCapabilityReport) {
    let _ = write!(
        output,
        "<td><strong>{}</strong><br><code>{}</code></td>",
        escape_html(&provider.display_name),
        escape_html(&provider.plugin_id)
    );
}

fn escape_html(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            _ => escaped.push(character),
        }
    }
    escaped
}

#[cfg(test)]
mod tests;
