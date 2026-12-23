//! Streaming A01 telemetry and payload fixtures for storage-v2 archive
//! qualification. This module is test-only prototype support: it uses the
//! normal Store and CompactStore admission paths, typed content grants and
//! bounded public pages without adding production wiring or a format change.

use crate::archive_lab::GrantHandle;
use crate::{
    CompactContentGrant, CompactStore, ExtensionId, MAX_TELEMETRY_PAYLOAD_BATCH_BYTES,
    MetadataGrantKind, MetadataGrantScope, ObservationBatch, ObservationIdentity, ObservationKind,
    Store, StoreError, StoredObservation, StoredScope, TelemetryBinding, TelemetryPayload,
    TelemetryPayloadRecord, TelemetryPayloadSelection,
};
use agenturm_kernel::metric::{
    MetricData, MetricKind, MetricNumber, MetricSeries, MetricTemporality,
};
use agenturm_kernel::{
    MetricPoint, ObservationKind as KernelObservationKind, ObservationPage, ObservationQuery,
    TraceSpan, TraceStatus, telemetry_summary::TraceSpanSummary,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub(crate) const D12T_SEED: u32 = 35_035;
pub(crate) const TELEMETRY_SOURCE_IDS: [&str; 2] = ["otlp.storage-a", "otlp.storage-b"];
pub(crate) const LEGACY_SOURCE_IDS: [&str; 2] = ["fixture.storage-a", "fixture.storage-b"];
const LEGACY_SESSIONS: u64 = 200;
const BASE_TIME_NS: u64 = 1_700_000_000_000_000_000;
const GAUGE_ID: &str = "4aa1568588f25420a34c5c8e09b04899ad7e035fdb5bcb4962f33f53f4210432";
const PAYLOAD_FIELD_BYTES: usize = 2048;
pub(crate) const D12T_SMOKE_PAGE_LIMIT: usize = 256;
const LOCAL_BATCH_OBSERVATION_LIMIT: usize = 1024;
const TELEMETRY_HEAVY_DIGEST: &str =
    "84227835e1f6ac5db3ab0053f0b406da82816abe45e458b1ebb96cba0bce9b7c";
const PAYLOAD_HEAVY_DIGEST: &str =
    "fa30a2e16b36c8df635115907da2e693de503fe5354dfb3c5e30fc3121dc45ae";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TelemetryFixtureMode {
    TelemetryHeavy,
    PayloadHeavy,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct TelemetryFixtureProfile {
    pub name: &'static str,
    pub mode: TelemetryFixtureMode,
    pub seed: u32,
    pub legacy_sources: [&'static str; 2],
    pub otlp_sources: [&'static str; 2],
    pub sessions: u64,
    pub metrics_per_source: u64,
    pub spans_per_source: u64,
    pub payloads_attached: bool,
}

pub(crate) const TELEMETRY_HEAVY_PROFILE: TelemetryFixtureProfile = TelemetryFixtureProfile {
    name: "telemetry-heavy",
    mode: TelemetryFixtureMode::TelemetryHeavy,
    seed: D12T_SEED,
    legacy_sources: LEGACY_SOURCE_IDS,
    otlp_sources: TELEMETRY_SOURCE_IDS,
    sessions: LEGACY_SESSIONS,
    metrics_per_source: 25_000,
    spans_per_source: 25_000,
    payloads_attached: false,
};

pub(crate) const PAYLOAD_HEAVY_PROFILE: TelemetryFixtureProfile = TelemetryFixtureProfile {
    name: "payload-heavy",
    mode: TelemetryFixtureMode::PayloadHeavy,
    seed: D12T_SEED,
    legacy_sources: LEGACY_SOURCE_IDS,
    otlp_sources: TELEMETRY_SOURCE_IDS,
    sessions: LEGACY_SESSIONS,
    metrics_per_source: 0,
    spans_per_source: 2_000,
    payloads_attached: true,
};

pub(crate) fn matched_telemetry_profiles() -> [TelemetryFixtureProfile; 2] {
    [TELEMETRY_HEAVY_PROFILE, PAYLOAD_HEAVY_PROFILE]
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct TelemetryFacts {
    pub producer_records: u64,
    pub observations: u64,
    pub distinct_scoped_events: u64,
    pub corrections: u64,
    pub sessions: u64,
    pub scoped_workers: u64,
    pub by_kind: BTreeMap<String, u64>,
    pub trace_span_summary_associations: u64,
    pub payload_items: u64,
    pub payload_rows: u64,
    pub payload_bytes: u64,
    pub adjacent_timestamp_ties: u64,
    pub fixture_digest: String,
    pub payload_digest: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct TelemetryFixtureOracle {
    pub profile: String,
    pub mode: TelemetryFixtureMode,
    pub seed: u32,
    pub sources: Vec<String>,
    pub source_mapping: BTreeMap<String, String>,
    pub facts: TelemetryFacts,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct TelemetrySidecarReport {
    pub role: String,
    pub filename: String,
    pub bytes: u64,
    pub sha256: String,
    pub included_once: bool,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct TelemetryPublicCoverage {
    pub page_limit: usize,
    pub pages: u64,
    pub rows: u64,
    pub sources: BTreeMap<String, u64>,
    pub kinds: BTreeMap<String, u64>,
    pub sessions: u64,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct TelemetryArmObservation {
    pub arm: String,
    pub fixture_digest: String,
    pub payload_digest: String,
    pub producer_records: u64,
    pub observations: u64,
    pub distinct_scoped_events: u64,
    pub corrections: u64,
    pub sessions: u64,
    pub scoped_workers: u64,
    pub by_kind: BTreeMap<String, u64>,
    pub trace_span_summary_associations: u64,
    pub payload_items: u64,
    pub payload_rows: u64,
    pub payload_bytes: u64,
    pub payload_table_rows: u64,
    pub stored_payload_digests_verified: u64,
    pub metadata_rows_with_payload_content: u64,
    pub adjacent_timestamp_ties: u64,
    pub pages: u64,
    pub public_rows: u64,
    pub page_limit: usize,
    pub database_file_bytes: u64,
    pub sidecars: Vec<TelemetrySidecarReport>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct TelemetryPayloadCoverage {
    /// Payload rows admitted by the normal Store/CompactStore admission path.
    pub admitted_payload_rows: u64,
    pub admitted_payload_bytes: u64,
    /// Payload-table text that metadata archiving does not support. These rows
    /// remain hot and are counted in full; they are never omitted or converted
    /// into metadata.
    pub unsupported_payload_rows: u64,
    pub unsupported_payload_bytes: u64,
    pub hot_payload_rows: u64,
    pub hot_payload_bytes: u64,
    pub archived_payload_rows: u64,
    pub archived_payload_bytes: u64,
    pub dropped_payload_rows: u64,
    pub dropped_payload_bytes: u64,
    pub metadata_rows_with_payload_content: u64,
    /// Raw UTF-8 payload text bytes are a strict lower bound on retained hot
    /// storage because SQLite row, header and index overhead are also present.
    pub retained_payload_lower_bound_bytes: u64,
    /// Every admitted payload row is accounted for in one coverage bucket.
    pub coverage_complete: bool,
    /// True only when every admitted payload row is archived.
    pub archive_complete: bool,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct TelemetryParityChecks {
    pub observations_equal: bool,
    pub counts_equal: bool,
    pub digests_equal: bool,
    pub payload_digests_equal: bool,
    pub ordering_equal: bool,
    pub public_coverage_equal: bool,
    pub trace_summary_associations_equal: bool,
    pub sidecars_equal: bool,
    pub metadata_payload_isolation: bool,
    pub stored_payload_digests_verified: bool,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct MatchedTelemetryProfile {
    pub profile: String,
    pub mode: TelemetryFixtureMode,
    pub fixture_origin: String,
    pub seed: u32,
    pub sources: Vec<String>,
    pub source_mapping: BTreeMap<String, String>,
    pub fixture_digest: String,
    pub payload_digest: String,
    pub producer_records: u64,
    pub observations: u64,
    pub distinct_scoped_events: u64,
    pub corrections: u64,
    pub sessions: u64,
    pub scoped_workers: u64,
    pub by_kind: BTreeMap<String, u64>,
    pub trace_span_summary_associations: u64,
    pub payload_items: u64,
    pub payload_rows: u64,
    pub payload_bytes: u64,
    pub adjacent_timestamp_ties: u64,
    pub legacy: TelemetryArmObservation,
    pub candidate: TelemetryArmObservation,
    pub public_coverage: TelemetryPublicCoverage,
    pub payload_coverage: TelemetryPayloadCoverage,
    pub baseline_main_database_bytes: u64,
    pub retained_payload_lower_bound_bytes: u64,
    pub payload_lower_bound_exceeds_thirty_percent_baseline_main_proxy: bool,
    pub measured_blocker: Option<String>,
    pub parity: TelemetryParityChecks,
}

#[derive(Clone, Debug)]
struct PlannedSource {
    name: String,
    mapping: String,
    rows: Vec<ExpectedRow>,
}

#[derive(Clone, Debug)]
struct ExpectedRow {
    observation: StoredObservation,
    payload: Option<TelemetryPayload>,
}

impl ExpectedRow {
    fn payload_record(&self) -> Result<Option<TelemetryPayloadRecord>, String> {
        let Some(payload) = &self.payload else {
            return Ok(None);
        };
        payload
            .validate()
            .map_err(|error| format!("synthetic telemetry payload rejected: {error}"))?;
        Ok(Some(TelemetryPayloadRecord {
            event_id: self.observation.event_id.clone(),
            payload: payload.clone(),
        }))
    }

    fn payload_bytes(&self) -> Result<usize, String> {
        match &self.payload {
            Some(payload) => payload
                .validate()
                .map_err(|error| format!("synthetic telemetry payload rejected: {error}")),
            None => Ok(0),
        }
    }
}

#[derive(Clone, Debug)]
struct FixturePlan {
    name: String,
    mode: TelemetryFixtureMode,
    seed: u32,
    origin: String,
    sources: Vec<PlannedSource>,
}

impl FixturePlan {
    fn new(
        name: &str,
        mode: TelemetryFixtureMode,
        seed: u32,
        origin: &str,
        mut sources: Vec<PlannedSource>,
    ) -> Result<Self, String> {
        sources.sort_by(|left, right| left.name.cmp(&right.name));
        for source in &mut sources {
            source.rows.sort_by(|left, right| {
                left.observation
                    .event_id
                    .cmp(&right.observation.event_id)
                    .then(left.observation.revision.cmp(&right.observation.revision))
            });
            for pair in source.rows.windows(2) {
                if pair[0].observation.event_id == pair[1].observation.event_id
                    && pair[0].observation.revision == pair[1].observation.revision
                {
                    return Err(format!(
                        "synthetic fixture repeats event {} revision {} in source {}",
                        pair[0].observation.event_id, pair[0].observation.revision, source.name
                    ));
                }
            }
        }
        Ok(Self {
            name: name.to_owned(),
            mode,
            seed,
            origin: origin.to_owned(),
            sources,
        })
    }

    fn source_mapping(&self) -> BTreeMap<String, String> {
        self.sources
            .iter()
            .map(|source| (source.name.clone(), source.mapping.clone()))
            .collect()
    }

    fn source_names(&self) -> Vec<String> {
        self.sources
            .iter()
            .map(|source| source.name.clone())
            .collect()
    }

    fn per_source_counts(&self) -> BTreeMap<String, u64> {
        self.sources
            .iter()
            .map(|source| (source.name.clone(), source.rows.len() as u64))
            .collect()
    }
}

#[derive(Clone)]
struct PendingSpan {
    source: String,
    trace_id: String,
    span_id: String,
    identity: ObservationIdentity,
    observed_at_unix_ns: u64,
    revision: u32,
}

struct ObservedAccumulator {
    digest: Sha256,
    payload_digest: Sha256,
    observations: u64,
    producer_records: u64,
    distinct_scoped_events: u64,
    corrections: u64,
    sessions: BTreeSet<(String, String)>,
    scoped_workers: BTreeSet<(String, Option<String>, String)>,
    by_kind: BTreeMap<String, u64>,
    payload_rows: u64,
    payload_bytes: u64,
    payload_items: u64,
    adjacent_timestamp_ties: u64,
    trace_span_summary_associations: u64,
    metadata_rows_with_payload_content: u64,
    current_source: Option<String>,
    previous_observed_at: Option<u64>,
    pending_span: Option<PendingSpan>,
}

struct AccumulatorResult {
    facts: TelemetryFacts,
    metadata_rows_with_payload_content: u64,
}

impl ObservedAccumulator {
    fn new() -> Self {
        Self {
            digest: Sha256::new(),
            payload_digest: Sha256::new(),
            observations: 0,
            producer_records: 0,
            distinct_scoped_events: 0,
            corrections: 0,
            sessions: BTreeSet::new(),
            scoped_workers: BTreeSet::new(),
            by_kind: BTreeMap::new(),
            payload_rows: 0,
            payload_bytes: 0,
            payload_items: 0,
            adjacent_timestamp_ties: 0,
            trace_span_summary_associations: 0,
            metadata_rows_with_payload_content: 0,
            current_source: None,
            previous_observed_at: None,
            pending_span: None,
        }
    }

    fn start_or_continue_source(&mut self, source: &str) -> Result<(), String> {
        if self.current_source.as_deref() != Some(source) {
            if let Some(pending) = &self.pending_span {
                return Err(format!(
                    "trace span {}:{} in {} has no associated summary before source change",
                    pending.trace_id, pending.span_id, pending.source
                ));
            }
            self.current_source = Some(source.to_owned());
            self.previous_observed_at = None;
        }
        Ok(())
    }

    fn feed_expected_row(&mut self, source: &str, row: &ExpectedRow) -> Result<(), String> {
        let observation = &row.observation;
        let kind = serde_json::to_value(&observation.kind)
            .map_err(|error| format!("serialize synthetic observation kind: {error}"))?;
        let payload = row
            .payload
            .as_ref()
            .map(serde_json::to_value)
            .transpose()
            .map_err(|error| format!("serialize synthetic payload: {error}"))?;
        self.feed_values(
            source,
            &observation.event_id,
            observation.revision,
            observation.observed_at_unix_ns,
            &observation.identity,
            &kind,
            payload.as_ref(),
            &kind,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn feed_values(
        &mut self,
        source: &str,
        event_id: &str,
        revision: u32,
        observed_at_unix_ns: u64,
        identity: &ObservationIdentity,
        kind: &serde_json::Value,
        payload: Option<&serde_json::Value>,
        kind_for_isolation: &serde_json::Value,
        stored_kind_json: Option<&str>,
    ) -> Result<(), String> {
        self.start_or_continue_source(source)?;
        if let Some(previous) = self.previous_observed_at
            && previous == observed_at_unix_ns
        {
            self.adjacent_timestamp_ties += 1;
        }
        self.previous_observed_at = Some(observed_at_unix_ns);

        let kind_name = kind
            .get("kind")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| format!("observation {event_id} has no kind label"))?;
        *self.by_kind.entry(kind_name.to_owned()).or_insert(0) += 1;
        if kind_name == "metric_point" || kind_name == "trace_span" {
            self.producer_records += 1;
        }
        self.observations += 1;
        if revision > 0 {
            self.corrections += 1;
        } else {
            self.distinct_scoped_events += 1;
        }
        if let Some(session_id) = &identity.session_id {
            self.sessions
                .insert((source.to_owned(), session_id.clone()));
        }
        if let Some(worker_id) = &identity.worker_id {
            self.scoped_workers.insert((
                source.to_owned(),
                identity.session_id.clone(),
                worker_id.clone(),
            ));
        }

        if kind_name == "trace_span_summary" {
            let Some(pending) = self.pending_span.take() else {
                return Err(format!(
                    "summary {event_id} has no structural span association"
                ));
            };
            let trace_id = kind
                .get("trace_id")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| format!("summary {event_id} lacks trace_id"))?;
            let span_id = kind
                .get("span_id")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| format!("summary {event_id} lacks span_id"))?;
            if pending.source != source
                || pending.trace_id != trace_id
                || pending.span_id != span_id
                || pending.identity != *identity
                || pending.observed_at_unix_ns != observed_at_unix_ns
                || pending.revision != revision
            {
                return Err(format!(
                    "summary {event_id} does not match its structural span identity/time"
                ));
            }
            self.trace_span_summary_associations += 1;
        } else if kind_name == "trace_span" {
            if let Some(pending) = &self.pending_span {
                return Err(format!(
                    "span {event_id} overlaps unassociated span {}:{}",
                    pending.trace_id, pending.span_id
                ));
            }
            let trace_id = kind
                .get("trace_id")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| format!("span {event_id} lacks trace_id"))?;
            let span_id = kind
                .get("span_id")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| format!("span {event_id} lacks span_id"))?;
            self.pending_span = Some(PendingSpan {
                source: source.to_owned(),
                trace_id: trace_id.to_owned(),
                span_id: span_id.to_owned(),
                identity: identity.clone(),
                observed_at_unix_ns,
                revision,
            });
        }

        let kind_text = canonical_json_value(kind)?;
        let payload_text = match payload {
            Some(payload) => Some(canonical_json_value(payload)?),
            None => None,
        };

        if let Some(payload) = payload {
            let isolation_text = canonical_json_value(kind_for_isolation)?;
            let mut bytes = 0u64;
            let object = payload
                .as_object()
                .ok_or_else(|| format!("payload for {event_id} is not a JSON object"))?;
            for value in object.values() {
                if let Some(text) = value.as_str() {
                    bytes += text.len() as u64;
                    if isolation_text.contains(text)
                        || stored_kind_json.is_some_and(|stored| stored.contains(text))
                    {
                        self.metadata_rows_with_payload_content += 1;
                        return Err(format!(
                            "private payload text for {event_id} appeared in observation metadata"
                        ));
                    }
                }
            }
            if bytes == 0 {
                return Err(format!("payload for {event_id} contains no counted bytes"));
            }
            self.payload_rows += 1;
            self.payload_bytes += bytes;
            if kind.get("parent_span_id").is_some() {
                self.payload_items += 1;
            }
            let payload_line = canonical_tuple_line(&[
                CanonicalField::String(source),
                CanonicalField::String(event_id),
                CanonicalField::Number(revision as u64),
                CanonicalField::Json(payload_text.as_deref().unwrap_or("null")),
            ]);
            self.payload_digest.update(payload_line.as_bytes());
        }

        let scope_label = match identity.scope {
            StoredScope::Source => "source",
            StoredScope::Session => "session",
        };
        let line = canonical_tuple_line(&[
            CanonicalField::String(source),
            CanonicalField::String(event_id),
            CanonicalField::Number(revision as u64),
            CanonicalField::Number(observed_at_unix_ns),
            CanonicalField::String(scope_label),
            CanonicalField::OptionalString(identity.session_id.as_deref()),
            CanonicalField::OptionalString(identity.worker_id.as_deref()),
            CanonicalField::OptionalString(identity.turn_id.as_deref()),
            CanonicalField::OptionalString(identity.operation_id.as_deref()),
            CanonicalField::Json(&kind_text),
            CanonicalField::OptionalJson(payload_text.as_deref()),
        ]);
        self.digest.update(line.as_bytes());
        Ok(())
    }

    fn finish(self) -> Result<AccumulatorResult, String> {
        if let Some(pending) = &self.pending_span {
            return Err(format!(
                "trace span {}:{} in {} has no associated summary",
                pending.trace_id, pending.span_id, pending.source
            ));
        }
        let fixture_digest = hex_lower(&self.digest.finalize());
        let payload_digest = hex_lower(&self.payload_digest.finalize());
        let result = AccumulatorResult {
            facts: TelemetryFacts {
                producer_records: self.producer_records,
                observations: self.observations,
                distinct_scoped_events: self.distinct_scoped_events,
                corrections: self.corrections,
                sessions: self.sessions.len() as u64,
                scoped_workers: self.scoped_workers.len() as u64,
                by_kind: self.by_kind,
                trace_span_summary_associations: self.trace_span_summary_associations,
                payload_items: self.payload_items,
                payload_rows: self.payload_rows,
                payload_bytes: self.payload_bytes,
                adjacent_timestamp_ties: self.adjacent_timestamp_ties,
                fixture_digest,
                payload_digest,
            },
            metadata_rows_with_payload_content: self.metadata_rows_with_payload_content,
        };
        Ok(result)
    }
}

enum CanonicalField<'a> {
    String(&'a str),
    OptionalString(Option<&'a str>),
    Number(u64),
    Json(&'a str),
    OptionalJson(Option<&'a str>),
}

fn canonical_tuple_line(fields: &[CanonicalField<'_>]) -> String {
    let mut line = String::new();
    line.push('[');
    for (index, field) in fields.iter().enumerate() {
        if index > 0 {
            line.push(',');
        }
        match field {
            CanonicalField::String(value) => {
                line.push_str(&serde_json::to_string(value).expect("JSON string encoding"));
            }
            CanonicalField::OptionalString(value) => match value {
                Some(value) => {
                    line.push_str(&serde_json::to_string(value).expect("JSON string encoding"));
                }
                None => line.push_str("null"),
            },
            CanonicalField::Number(value) => {
                line.push_str(&value.to_string());
            }
            CanonicalField::Json(value) => line.push_str(value),
            CanonicalField::OptionalJson(value) => match value {
                Some(value) => line.push_str(value),
                None => line.push_str("null"),
            },
        }
    }
    line.push_str("]\n");
    line
}

fn canonical_json_value(value: &serde_json::Value) -> Result<String, String> {
    let mut encoded = String::new();
    write_canonical_json(value, &mut encoded)?;
    Ok(encoded)
}

fn write_canonical_json(value: &serde_json::Value, out: &mut String) -> Result<(), String> {
    match value {
        serde_json::Value::Null => out.push_str("null"),
        serde_json::Value::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
        serde_json::Value::Number(value) => out.push_str(&value.to_string()),
        serde_json::Value::String(value) => {
            out.push_str(&serde_json::to_string(value).map_err(|error| error.to_string())?);
        }
        serde_json::Value::Array(values) => {
            out.push('[');
            for (index, value) in values.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical_json(value, out)?;
            }
            out.push(']');
        }
        serde_json::Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (index, key) in keys.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(*key).map_err(|error| error.to_string())?);
                out.push(':');
                write_canonical_json(&map[*key], out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push_str(&format!("{byte:02x}"));
    }
    output
}

fn canonical_trace_id(seed: u32) -> String {
    format!("5702a01f0000000000000000{seed:08x}")
}

fn canonical_span_id(index: u64) -> String {
    format!("{:016x}", index + 1)
}

fn canonical_end_time(index: u64) -> u64 {
    BASE_TIME_NS + index / 4
}

fn canonical_metric_time(index: u64) -> u64 {
    BASE_TIME_NS + index
}

fn canonical_session(index: u64) -> String {
    format!("session-{:04}", index % (LEGACY_SESSIONS / 2))
}

fn canonical_metric_series() -> MetricSeries {
    MetricSeries {
        id: GAUGE_ID.to_owned(),
        name: "fixture.gauge".to_owned(),
        unit: "1".to_owned(),
        service: None,
        scope: None,
        kind: MetricKind::Gauge,
        temporality: MetricTemporality::Unspecified,
        monotonic: None,
    }
}

/// SHAKE256 as used by `scripts/storage_v2/expected.py::payload_text`.
/// Kept local and test-only so the fixture adds no dependency or production
/// parsing path.
fn shake256(input: &[u8], output_bytes: usize) -> Vec<u8> {
    const RATE: usize = 136;
    let mut state = [0u64; 25];
    let mut padded = input.to_vec();
    padded.push(0x1f);
    while !padded.len().is_multiple_of(RATE) {
        padded.push(0);
    }
    if let Some(last) = padded.last_mut() {
        *last ^= 0x80;
    }
    for block in padded.as_chunks::<RATE>().0 {
        for (index, chunk) in block.as_chunks::<8>().0.iter().enumerate() {
            state[index] ^= u64::from_le_bytes(*chunk);
        }
        keccak_f1600(&mut state);
    }
    let mut output = Vec::with_capacity(output_bytes);
    while output.len() < output_bytes {
        for lane in &state[..RATE / 8] {
            let bytes = lane.to_le_bytes();
            let remaining = output_bytes - output.len();
            output.extend_from_slice(&bytes[..remaining.min(8)]);
            if output.len() == output_bytes {
                break;
            }
        }
        if output.len() < output_bytes {
            keccak_f1600(&mut state);
        }
    }
    output
}

fn keccak_f1600(state: &mut [u64; 25]) {
    const ROTATION: [u32; 25] = [
        0, 1, 62, 28, 27, 36, 44, 6, 55, 20, 3, 10, 43, 25, 39, 41, 45, 15, 21, 8, 18, 2, 61, 56,
        14,
    ];
    const ROUND_CONSTANTS: [u64; 24] = [
        0x0000000000000001,
        0x0000000000008082,
        0x800000000000808a,
        0x8000000080008000,
        0x000000000000808b,
        0x0000000080000001,
        0x8000000080008081,
        0x8000000000008009,
        0x000000000000008a,
        0x0000000000000088,
        0x0000000080008009,
        0x000000008000000a,
        0x000000008000808b,
        0x800000000000008b,
        0x8000000000008089,
        0x8000000000008003,
        0x8000000000008002,
        0x8000000000000080,
        0x000000000000800a,
        0x800000008000000a,
        0x8000000080008081,
        0x8000000000008080,
        0x0000000080000001,
        0x8000000080008008,
    ];
    for round in ROUND_CONSTANTS {
        let mut c = [0u64; 5];
        for x in 0..5 {
            c[x] = state[x] ^ state[x + 5] ^ state[x + 10] ^ state[x + 15] ^ state[x + 20];
        }
        let mut d = [0u64; 5];
        for x in 0..5 {
            d[x] = c[(x + 4) % 5] ^ c[(x + 1) % 5].rotate_left(1);
        }
        for y in 0..5 {
            for x in 0..5 {
                state[x + 5 * y] ^= d[x];
            }
        }
        let mut b = [0u64; 25];
        for x in 0..5 {
            for y in 0..5 {
                let source = x + 5 * y;
                let destination = y + 5 * ((2 * x + 3 * y) % 5);
                b[destination] = state[source].rotate_left(ROTATION[source]);
            }
        }
        for y in 0..5 {
            for x in 0..5 {
                state[x + 5 * y] =
                    b[x + 5 * y] ^ ((!b[(x + 1) % 5 + 5 * y]) & b[(x + 2) % 5 + 5 * y]);
            }
        }
        state[0] ^= round;
    }
}

pub(crate) fn payload_text(seed: u32, index: u64, field: &str) -> String {
    let input = format!("storage-v2:{seed}:{index}:{field}");
    hex_lower(&shake256(input.as_bytes(), PAYLOAD_FIELD_BYTES / 2))
}

fn telemetry_binding(source: &str) -> Result<TelemetryBinding, String> {
    let source_id =
        ExtensionId::parse(source.to_owned()).map_err(|_| format!("invalid source ID {source}"))?;
    Ok(TelemetryBinding {
        source_id,
        native_source_id: None,
    })
}

fn canonical_rows_for_source(
    profile: &TelemetryFixtureProfile,
    owner: &str,
) -> Result<Vec<ExpectedRow>, String> {
    let mut rows = Vec::new();
    let trace_id = canonical_trace_id(profile.seed);
    for index in 0..profile.metrics_per_source {
        let at = canonical_metric_time(index);
        let value = ((profile.seed as u64 + index) % 4093) as i64;
        let point = MetricPoint {
            series: canonical_metric_series(),
            start_unix_ns: None,
            flags: 0,
            data: MetricData::Gauge {
                value: Some(MetricNumber::Int(value)),
            },
            exemplars: Vec::new(),
        };
        let event_id = format!("otlp-metric:{GAUGE_ID}:x:{at}");
        rows.push(ExpectedRow {
            observation: StoredObservation {
                event_id,
                revision: 0,
                identity: ObservationIdentity {
                    scope: StoredScope::Source,
                    session_id: None,
                    worker_id: None,
                    turn_id: None,
                    operation_id: None,
                },
                observed_at_unix_ns: at,
                kind: ObservationKind::MetricPoint(point),
            },
            payload: None,
        });
    }
    for index in 0..profile.spans_per_source {
        let end = canonical_end_time(index);
        let session_index = if profile.payloads_attached {
            index / 2
        } else {
            index
        };
        let session = canonical_session(session_index);
        let span_id = canonical_span_id(index);
        let event_id = format!("otlp:{trace_id}:{span_id}");
        let identity = ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some(session.clone()),
            worker_id: None,
            turn_id: None,
            operation_id: None,
        };
        let parent_span_id = if profile.payloads_attached && index % 2 == 1 {
            Some(format!("{index:016x}"))
        } else {
            None
        };
        let span = TraceSpan {
            trace_id: trace_id.clone(),
            span_id: span_id.clone(),
            parent_span_id,
            target_source_id: None,
            target_operation_id: None,
            started_at_unix_ns: end - 10,
            status: TraceStatus::Unset,
        };
        let payload = profile.payloads_attached.then(|| TelemetryPayload {
            input: Some(payload_text(profile.seed, index, "input")),
            output: Some(payload_text(profile.seed, index, "output")),
        });
        if let Some(payload) = &payload {
            payload
                .validate()
                .map_err(|error| format!("canonical payload invalid for {owner}: {error}"))?;
        }
        rows.push(ExpectedRow {
            observation: StoredObservation {
                event_id: event_id.clone(),
                revision: 0,
                identity: identity.clone(),
                observed_at_unix_ns: end,
                kind: ObservationKind::TraceSpan(span),
            },
            payload,
        });
        rows.push(ExpectedRow {
            observation: StoredObservation {
                event_id: format!("{event_id}:summary"),
                revision: 0,
                identity,
                observed_at_unix_ns: end,
                kind: ObservationKind::TraceSpanSummary(TraceSpanSummary {
                    trace_id: trace_id.clone(),
                    span_id,
                    agent_run: false,
                    reported_error: false,
                }),
            },
            payload: None,
        });
    }
    Ok(rows)
}

fn canonical_fixture_plan(profile: &TelemetryFixtureProfile) -> Result<FixturePlan, String> {
    let mut sources = Vec::with_capacity(profile.otlp_sources.len());
    for (index, owner) in profile.otlp_sources.iter().enumerate() {
        sources.push(PlannedSource {
            name: (*owner).to_owned(),
            mapping: profile.legacy_sources[index].to_owned(),
            rows: canonical_rows_for_source(profile, owner)?,
        });
    }
    FixturePlan::new(
        profile.name,
        profile.mode,
        profile.seed,
        "canonical_a01",
        sources,
    )
}

#[allow(dead_code)] // Exposed for D14 shared runner integration.
pub(crate) fn canonical_fixture_oracle(
    profile: &TelemetryFixtureProfile,
) -> Result<TelemetryFixtureOracle, String> {
    let plan = canonical_fixture_plan(profile)?;
    oracle_for_plan(&plan)
}

fn oracle_for_plan(plan: &FixturePlan) -> Result<TelemetryFixtureOracle, String> {
    let mut accumulator = ObservedAccumulator::new();
    for source in &plan.sources {
        for row in &source.rows {
            accumulator.feed_expected_row(&source.name, row)?;
        }
    }
    let result = accumulator.finish()?;
    if result.metadata_rows_with_payload_content != 0 {
        return Err("synthetic oracle leaked payload content into metadata".to_owned());
    }
    Ok(TelemetryFixtureOracle {
        profile: plan.name.clone(),
        mode: plan.mode,
        seed: plan.seed,
        sources: plan.source_names(),
        source_mapping: plan.source_mapping(),
        facts: result.facts,
    })
}

pub(crate) trait TelemetryFixtureWriter {
    fn fixture_cursor(&self, source: &str) -> Result<Option<String>, String>;
    fn admit_fixture_batch(
        &mut self,
        batch: &ObservationBatch,
        binding: &TelemetryBinding,
        payloads: &[TelemetryPayloadRecord],
        payload_grant: Option<&GrantHandle>,
    ) -> Result<(), String>;
}

impl TelemetryFixtureWriter for Store {
    fn fixture_cursor(&self, source: &str) -> Result<Option<String>, String> {
        self.source_cursor(source)
            .map_err(|error| format!("legacy source cursor for {source}: {error}"))
    }

    fn admit_fixture_batch(
        &mut self,
        batch: &ObservationBatch,
        binding: &TelemetryBinding,
        payloads: &[TelemetryPayloadRecord],
        _payload_grant: Option<&GrantHandle>,
    ) -> Result<(), String> {
        self.commit_telemetry_batch(batch, binding, payloads)
            .map_err(|error| format!("legacy telemetry admission: {error}"))?;
        Ok(())
    }
}

impl TelemetryFixtureWriter for CompactStore {
    fn fixture_cursor(&self, source: &str) -> Result<Option<String>, String> {
        self.source_cursor(source)
            .map_err(|error| format!("candidate source cursor for {source}: {error}"))
    }

    fn admit_fixture_batch(
        &mut self,
        batch: &ObservationBatch,
        binding: &TelemetryBinding,
        payloads: &[TelemetryPayloadRecord],
        _payload_grant: Option<&GrantHandle>,
    ) -> Result<(), String> {
        self.commit_telemetry_batch(batch, binding, payloads)
            .map_err(|error| format!("candidate telemetry admission: {error}"))?;
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn flush_writer_batch<W: TelemetryFixtureWriter>(
    writer: &mut W,
    source: &str,
    binding: &TelemetryBinding,
    expected_cursor: &mut Option<String>,
    batch_number: &mut u64,
    rows: &mut Vec<StoredObservation>,
    payloads: &mut Vec<TelemetryPayloadRecord>,
    payload_bytes: &mut usize,
    payload_grant: Option<&GrantHandle>,
    plan: &FixturePlan,
) -> Result<(), String> {
    if rows.is_empty() {
        return Ok(());
    }
    let next_cursor = format!(
        "v2-d12t-{}-{}-{}-{}",
        plan.name, plan.seed, source, *batch_number
    );
    let batch = ObservationBatch::new_deterministic(
        source,
        expected_cursor.clone(),
        next_cursor.clone(),
        std::mem::take(rows),
    )
    .map_err(|error| format!("build deterministic batch for {source}: {error}"))?;
    writer.admit_fixture_batch(&batch, binding, payloads, payload_grant)?;
    *expected_cursor = Some(next_cursor);
    *batch_number += 1;
    payloads.clear();
    *payload_bytes = 0;
    Ok(())
}

fn populate_plan<W: TelemetryFixtureWriter>(
    writer: &mut W,
    plan: &FixturePlan,
) -> Result<(), String> {
    populate_plan_with_grants(writer, plan, &BTreeMap::new())
}

fn populate_plan_with_grants<W: TelemetryFixtureWriter>(
    writer: &mut W,
    plan: &FixturePlan,
    payload_grants: &BTreeMap<String, GrantHandle>,
) -> Result<(), String> {
    for source in &plan.sources {
        let binding = telemetry_binding(&source.name)?;
        let mut expected_cursor = writer.fixture_cursor(&source.name)?;
        let mut batch_number = 0u64;
        let mut rows = Vec::new();
        let mut payloads = Vec::new();
        let mut payload_bytes = 0usize;
        for row in &source.rows {
            let record = row.payload_record()?;
            let incoming_bytes = row.payload_bytes()?;
            if !rows.is_empty()
                && (rows.len() >= LOCAL_BATCH_OBSERVATION_LIMIT
                    || payload_bytes + incoming_bytes > MAX_TELEMETRY_PAYLOAD_BATCH_BYTES)
            {
                flush_writer_batch(
                    writer,
                    &source.name,
                    &binding,
                    &mut expected_cursor,
                    &mut batch_number,
                    &mut rows,
                    &mut payloads,
                    &mut payload_bytes,
                    payload_grants.get(&source.name),
                    plan,
                )?;
            }
            rows.push(row.observation.clone());
            if let Some(record) = record {
                payloads.push(record);
                payload_bytes += incoming_bytes;
            }
        }
        flush_writer_batch(
            writer,
            &source.name,
            &binding,
            &mut expected_cursor,
            &mut batch_number,
            &mut rows,
            &mut payloads,
            &mut payload_bytes,
            payload_grants.get(&source.name),
            plan,
        )?;
    }
    Ok(())
}

pub(crate) fn populate_legacy_profile(
    profile: &TelemetryFixtureProfile,
    store: &mut Store,
) -> Result<TelemetryFixtureOracle, String> {
    let plan = canonical_fixture_plan(profile)?;
    populate_plan(store, &plan)?;
    oracle_for_plan(&plan)
}

pub(crate) fn populate_candidate_profile(
    profile: &TelemetryFixtureProfile,
    candidate: &mut CompactStore,
) -> Result<TelemetryFixtureOracle, String> {
    let plan = canonical_fixture_plan(profile)?;
    populate_plan(candidate, &plan)?;
    oracle_for_plan(&plan)
}

/// Run the canonical D12T fixture plan through a test-only archive candidate
/// implementing the same streaming writer contract as the V1/V5 fixtures.
pub(crate) fn populate_writer_profile<W: TelemetryFixtureWriter>(
    profile: &TelemetryFixtureProfile,
    writer: &mut W,
    payload_grants: &BTreeMap<String, GrantHandle>,
) -> Result<TelemetryFixtureOracle, String> {
    let plan = canonical_fixture_plan(profile)?;
    populate_plan_with_grants(writer, &plan, payload_grants)?;
    oracle_for_plan(&plan)
}

#[derive(Clone, Copy)]
enum ArmSql {
    Legacy,
    CompactV5,
}

struct VerifiedArm {
    facts: TelemetryFacts,
    payload_table_rows: u64,
    stored_payload_digests_verified: u64,
    metadata_rows_with_payload_content: u64,
}

fn arm_label(arm: ArmSql) -> &'static str {
    match arm {
        ArmSql::Legacy => "legacy_v1",
        ArmSql::CompactV5 => "compact_v5",
    }
}

fn scope_from_str(scope: &str) -> Result<StoredScope, String> {
    match scope {
        "source" => Ok(StoredScope::Source),
        "session" => Ok(StoredScope::Session),
        other => Err(format!("unexpected stored observation scope {other}")),
    }
}

fn verify_sql_arm(
    arm: ArmSql,
    connection: &Connection,
    plan: &FixturePlan,
    expected: &TelemetryFacts,
) -> Result<VerifiedArm, String> {
    let mut accumulator = ObservedAccumulator::new();
    let mut stored_payload_digests_verified = 0u64;
    for source in &plan.sources {
        let (query, parameter_as_blob) = match arm {
            ArmSql::Legacy => (
                "SELECT o.event_id, o.revision, o.observed_at_unix_ns, o.scope,
                        o.session_id, o.worker_id, o.turn_id, o.operation_id,
                        o.kind_json, p.payload_json, p.payload_digest
                 FROM agenturm_observations AS o
                 LEFT JOIN agenturm_telemetry_payloads AS p
                   ON p.source_id = o.source_id AND p.event_id = o.event_id
                  AND p.revision = o.revision
                 WHERE o.source_id = ?1
                 ORDER BY o.event_id, o.revision",
                false,
            ),
            ArmSql::CompactV5 => (
                "SELECT o.event_id, o.revision, o.observed_at_unix_ns, o.scope,
                        ss.session_id, o.worker_id, o.turn_id, o.operation_id,
                        o.kind_json, p.payload_json, p.payload_digest
                 FROM agenturm_observations AS o
                 JOIN agenturm_v2_source_keys AS s ON s.source_key = o.source_key
                 LEFT JOIN agenturm_v2_session_keys AS ss
                   ON ss.session_key = o.session_key AND ss.source_key = o.source_key
                 LEFT JOIN agenturm_telemetry_payloads AS p
                   ON p.source_key = o.source_key AND p.event_id = o.event_id
                  AND p.revision = o.revision
                 WHERE CAST(s.source_id AS TEXT) = ?1
                 ORDER BY o.event_id, o.revision",
                false,
            ),
        };
        let _ = parameter_as_blob;
        let mut statement = connection
            .prepare(query)
            .map_err(|error| format!("{} verify query prepare: {error}", arm_label(arm)))?;
        let mut rows = statement
            .query(params![source.name])
            .map_err(|error| format!("{} verify query: {error}", arm_label(arm)))?;
        while let Some(row) = rows
            .next()
            .map_err(|error| format!("{} verify row: {error}", arm_label(arm)))?
        {
            let event_id: String = row
                .get(0)
                .map_err(|error| format!("{} event_id read: {error}", arm_label(arm)))?;
            let revision: i64 = row
                .get(1)
                .map_err(|error| format!("{} revision read: {error}", arm_label(arm)))?;
            let revision = u32::try_from(revision)
                .map_err(|_| format!("{} revision out of range", arm_label(arm)))?;
            let observed_at: i64 = row
                .get(2)
                .map_err(|error| format!("{} observed_at read: {error}", arm_label(arm)))?;
            let observed_at = u64::try_from(observed_at)
                .map_err(|_| format!("{} observed_at out of range", arm_label(arm)))?;
            let scope_text: String = row
                .get(3)
                .map_err(|error| format!("{} scope read: {error}", arm_label(arm)))?;
            let scope = scope_from_str(&scope_text)?;
            let session_id: Option<String> = match arm {
                ArmSql::Legacy => row
                    .get(4)
                    .map_err(|error| format!("{} session read: {error}", arm_label(arm)))?,
                ArmSql::CompactV5 => {
                    let raw: Option<Vec<u8>> = row
                        .get(4)
                        .map_err(|error| format!("{} session read: {error}", arm_label(arm)))?;
                    raw.map(|bytes| {
                        String::from_utf8(bytes)
                            .map_err(|_| format!("{} session ID is not UTF-8", arm_label(arm)))
                    })
                    .transpose()?
                }
            };
            let worker_id: Option<String> = row
                .get(5)
                .map_err(|error| format!("{} worker read: {error}", arm_label(arm)))?;
            let turn_id: Option<String> = row
                .get(6)
                .map_err(|error| format!("{} turn read: {error}", arm_label(arm)))?;
            let operation_id: Option<String> = row
                .get(7)
                .map_err(|error| format!("{} operation read: {error}", arm_label(arm)))?;
            let kind_json: String = row
                .get(8)
                .map_err(|error| format!("{} kind_json read: {error}", arm_label(arm)))?;
            let payload_json: Option<String> = row
                .get(9)
                .map_err(|error| format!("{} payload_json read: {error}", arm_label(arm)))?;
            let payload_digest: Option<Vec<u8>> = row
                .get(10)
                .map_err(|error| format!("{} payload_digest read: {error}", arm_label(arm)))?;
            let kind: serde_json::Value = serde_json::from_str(&kind_json)
                .map_err(|error| format!("{} kind_json parse: {error}", arm_label(arm)))?;
            let payload_value = payload_json
                .as_deref()
                .map(serde_json::from_str::<serde_json::Value>)
                .transpose()
                .map_err(|error| format!("{} payload_json parse: {error}", arm_label(arm)))?;
            if let Some(payload_value) = &payload_value {
                let payload_canonical = canonical_json_value(payload_value)?;
                let mut digest = Sha256::new();
                digest.update(b"agenturm-telemetry-payload/1\0");
                digest.update(payload_canonical.as_bytes());
                let computed: [u8; 32] = digest.finalize().into();
                if payload_digest.as_deref() != Some(computed.as_slice()) {
                    return Err(format!(
                        "{} stored payload digest mismatch for {} {}",
                        arm_label(arm),
                        source.name,
                        event_id
                    ));
                }
                stored_payload_digests_verified += 1;
            } else if let Some(digest) = &payload_digest
                && digest.len() != 32
            {
                return Err(format!(
                    "{} stored payload digest has invalid length for {} {}",
                    arm_label(arm),
                    source.name,
                    event_id
                ));
            }
            let identity = ObservationIdentity {
                scope,
                session_id,
                worker_id,
                turn_id,
                operation_id,
            };
            accumulator.feed_values(
                &source.name,
                &event_id,
                revision,
                observed_at,
                &identity,
                &kind,
                payload_value.as_ref(),
                &kind,
                Some(&kind_json),
            )?;
        }
    }
    let result = accumulator.finish()?;
    if result.metadata_rows_with_payload_content != 0 {
        return Err(format!(
            "{} converted private payload content into observation metadata",
            arm_label(arm)
        ));
    }
    let total_observations: i64 = connection
        .query_row("SELECT COUNT(*) FROM agenturm_observations", [], |row| {
            row.get(0)
        })
        .map_err(|error| format!("{} total observation count: {error}", arm_label(arm)))?;
    if total_observations as u64 != result.facts.observations {
        return Err(format!(
            "{} admitted observation count {} differs from verified rows {}",
            arm_label(arm),
            total_observations,
            result.facts.observations
        ));
    }
    let total_payload_rows: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM agenturm_telemetry_payloads",
            [],
            |row| row.get(0),
        )
        .map_err(|error| format!("{} total payload row count: {error}", arm_label(arm)))?;
    if total_payload_rows as u64 != result.facts.payload_rows {
        return Err(format!(
            "{} payload table row count {} differs from admitted payload rows {}",
            arm_label(arm),
            total_payload_rows,
            result.facts.payload_rows
        ));
    }
    if stored_payload_digests_verified != result.facts.payload_rows {
        return Err(format!(
            "{} verified stored payload digests {} differ from payload rows {}",
            arm_label(arm),
            stored_payload_digests_verified,
            result.facts.payload_rows
        ));
    }
    compare_facts(arm_label(arm), &result.facts, expected)?;
    Ok(VerifiedArm {
        facts: result.facts,
        payload_table_rows: total_payload_rows as u64,
        stored_payload_digests_verified,
        metadata_rows_with_payload_content: result.metadata_rows_with_payload_content,
    })
}

fn compare_facts(
    arm: &str,
    observed: &TelemetryFacts,
    expected: &TelemetryFacts,
) -> Result<(), String> {
    if observed.observations != expected.observations {
        return Err(format!(
            "{arm} admitted observation count {} does not match expected {}",
            observed.observations, expected.observations
        ));
    }
    if observed.producer_records != expected.producer_records {
        return Err(format!(
            "{arm} producer record count {} does not match expected {}",
            observed.producer_records, expected.producer_records
        ));
    }
    if observed.distinct_scoped_events != expected.distinct_scoped_events
        || observed.corrections != expected.corrections
    {
        return Err(format!(
            "{arm} distinct/correction counts ({}, {}) do not match expected ({}, {})",
            observed.distinct_scoped_events,
            observed.corrections,
            expected.distinct_scoped_events,
            expected.corrections
        ));
    }
    if observed.sessions != expected.sessions || observed.scoped_workers != expected.scoped_workers
    {
        return Err(format!(
            "{arm} session/worker counts ({}, {}) do not match expected ({}, {})",
            observed.sessions, observed.scoped_workers, expected.sessions, expected.scoped_workers
        ));
    }
    if observed.by_kind != expected.by_kind {
        return Err(format!(
            "{arm} kind counts differ: observed {:?}, expected {:?}",
            observed.by_kind, expected.by_kind
        ));
    }
    if observed.trace_span_summary_associations != expected.trace_span_summary_associations {
        return Err(format!(
            "{arm} span-summary associations {} do not match expected {}",
            observed.trace_span_summary_associations, expected.trace_span_summary_associations
        ));
    }
    if observed.payload_rows != expected.payload_rows
        || observed.payload_bytes != expected.payload_bytes
        || observed.payload_items != expected.payload_items
    {
        return Err(format!(
            "{arm} payload coverage rows/bytes/items ({}, {}, {}) does not match expected ({}, {}, {})",
            observed.payload_rows,
            observed.payload_bytes,
            observed.payload_items,
            expected.payload_rows,
            expected.payload_bytes,
            expected.payload_items
        ));
    }
    if observed.adjacent_timestamp_ties != expected.adjacent_timestamp_ties {
        return Err(format!(
            "{arm} adjacent timestamp ties {} do not match expected {}",
            observed.adjacent_timestamp_ties, expected.adjacent_timestamp_ties
        ));
    }
    if observed.fixture_digest != expected.fixture_digest {
        return Err(format!(
            "{arm} source digest {} does not match expected source digest {}",
            observed.fixture_digest, expected.fixture_digest
        ));
    }
    if observed.payload_digest != expected.payload_digest {
        return Err(format!(
            "{arm} payload digest {} does not match expected payload digest {}",
            observed.payload_digest, expected.payload_digest
        ));
    }
    Ok(())
}

fn observation_kind_label(kind: &KernelObservationKind) -> &'static str {
    match kind {
        KernelObservationKind::MetricPoint(_) => "metric_point",
        KernelObservationKind::TraceSpan(_) => "trace_span",
        KernelObservationKind::TraceSpanSummary(_) => "trace_span_summary",
        _ => "other",
    }
}

fn compare_public_pages(
    legacy: &Store,
    candidate: &CompactStore,
    plan: &FixturePlan,
    expected: &TelemetryFacts,
    page_limit: usize,
) -> Result<TelemetryPublicCoverage, String> {
    if page_limit == 0 {
        return Err("bounded page limit must be nonzero".to_owned());
    }
    let mut legacy_query = ObservationQuery::latest(page_limit);
    let mut candidate_query = ObservationQuery::latest(page_limit);
    let mut pages = 0u64;
    let mut rows_seen = 0u64;
    let mut sources = BTreeMap::new();
    let mut kinds = BTreeMap::new();
    let mut sessions = BTreeSet::new();
    loop {
        let legacy_page: ObservationPage = legacy
            .query_observations(&legacy_query)
            .map_err(|error| format!("legacy public page {pages}: {error}"))?;
        let candidate_page: ObservationPage = candidate
            .query_observations(&candidate_query)
            .map_err(|error| format!("candidate public page {pages}: {error}"))?;
        if legacy_page.observations.len() > page_limit
            || candidate_page.observations.len() > page_limit
        {
            return Err(format!(
                "public page {pages} exceeded bounded limit {page_limit}"
            ));
        }
        if legacy_page.observations != candidate_page.observations {
            let mismatch_index = legacy_page
                .observations
                .iter()
                .zip(candidate_page.observations.iter())
                .position(|(left, right)| left != right)
                .unwrap_or_else(|| {
                    legacy_page
                        .observations
                        .len()
                        .min(candidate_page.observations.len())
                });
            return Err(format!(
                "public page {pages} authorized details/order mismatch at row {mismatch_index}"
            ));
        }
        if legacy_page.has_more != candidate_page.has_more {
            return Err(format!("public page {pages} has_more differs between arms"));
        }
        pages += 1;
        for observation in &legacy_page.observations {
            rows_seen += 1;
            *sources
                .entry(observation.harness_id.as_str().to_owned())
                .or_insert(0) += 1;
            *kinds
                .entry(observation_kind_label(&observation.kind).to_owned())
                .or_insert(0) += 1;
            if let Some(session_id) = &observation.identity.session_id {
                sessions.insert((
                    observation.harness_id.as_str().to_owned(),
                    session_id.clone(),
                ));
            }
        }
        if !legacy_page.has_more {
            break;
        }
        let legacy_position = legacy_page
            .older_position()
            .ok_or_else(|| format!("legacy public page {pages} missing older cursor"))?;
        let candidate_position = candidate_page
            .older_position()
            .ok_or_else(|| format!("candidate public page {pages} missing older cursor"))?;
        legacy_query = ObservationQuery {
            before: Some(legacy_position),
            snapshot_id: Some(legacy_page.snapshot_id),
            ..ObservationQuery::latest(page_limit)
        };
        candidate_query = ObservationQuery {
            before: Some(candidate_position),
            snapshot_id: Some(candidate_page.snapshot_id),
            ..ObservationQuery::latest(page_limit)
        };
    }
    if rows_seen != expected.observations {
        return Err(format!(
            "public page rows {rows_seen} do not cover admitted observations {}",
            expected.observations
        ));
    }
    let expected_sources = plan.per_source_counts();
    if sources != expected_sources {
        return Err(format!(
            "public source coverage differs: observed {sources:?}, expected {expected_sources:?}"
        ));
    }
    if kinds != expected.by_kind {
        return Err(format!(
            "public kind coverage differs: observed {kinds:?}, expected {:?}",
            expected.by_kind
        ));
    }
    if sessions.len() as u64 != expected.sessions {
        return Err(format!(
            "public session coverage {} differs from expected {}",
            sessions.len(),
            expected.sessions
        ));
    }
    Ok(TelemetryPublicCoverage {
        page_limit,
        pages,
        rows: rows_seen,
        sources,
        kinds,
        sessions: sessions.len() as u64,
    })
}

fn hash_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|error| format!("open {}: {error}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("read {}: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

fn inventory_sidecars(db_path: &Path) -> Result<Vec<TelemetrySidecarReport>, String> {
    let db_name = db_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("invalid database filename {}", db_path.display()))?;
    let parent = db_path
        .parent()
        .ok_or_else(|| format!("database {} has no parent", db_path.display()))?;
    let lock_name = format!(".{db_name}.agenturm-writer.lock");
    let mut found: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut insert = |role: &str, path: PathBuf| -> Result<(), String> {
        if found.insert(role.to_owned(), path).is_some() {
            return Err(format!("duplicate sidecar role {role} for {db_name}"));
        }
        Ok(())
    };
    insert("main", db_path.to_path_buf())?;
    let entries = fs::read_dir(parent)
        .map_err(|error| format!("scan sidecars in {}: {error}", parent.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("scan sidecar entry: {error}"))?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if name == lock_name {
            insert("writer_lease", path)?;
        } else if name == db_name {
            continue;
        } else if let Some(suffix) = name.strip_prefix(&format!("{db_name}-")) {
            let role = match suffix {
                "wal" => "wal",
                "shm" => "shm",
                "journal" => "journal",
                other => {
                    return Err(format!(
                        "unexpected sidecar {name} for {db_name} (suffix {other})"
                    ));
                }
            };
            insert(role, path)?;
        }
    }
    let mut reports = Vec::with_capacity(found.len());
    for (role, path) in found {
        let metadata = fs::metadata(&path)
            .map_err(|error| format!("metadata for {}: {error}", path.display()))?;
        reports.push(TelemetrySidecarReport {
            role,
            filename: path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default()
                .to_owned(),
            bytes: metadata.len(),
            sha256: hash_file(&path)?,
            included_once: true,
        });
    }
    reports.sort_by(|left, right| left.role.cmp(&right.role));
    Ok(reports)
}

fn verify_sidecar_parity(
    legacy_db: &Path,
    candidate_db: &Path,
) -> Result<(Vec<TelemetrySidecarReport>, Vec<TelemetrySidecarReport>), String> {
    let legacy = inventory_sidecars(legacy_db)?;
    let candidate = inventory_sidecars(candidate_db)?;
    for required in ["main", "writer_lease", "shm", "wal"] {
        if !legacy.iter().any(|report| report.role == required) {
            return Err(format!(
                "legacy sidecar parity failed: missing sidecar role {required}"
            ));
        }
        if !candidate.iter().any(|report| report.role == required) {
            return Err(format!(
                "candidate sidecar parity failed: missing sidecar role {required}"
            ));
        }
    }
    let legacy_roles: BTreeSet<&str> = legacy.iter().map(|report| report.role.as_str()).collect();
    let candidate_roles: BTreeSet<&str> = candidate
        .iter()
        .map(|report| report.role.as_str())
        .collect();
    if legacy_roles != candidate_roles {
        return Err(format!(
            "sidecar parity failed: legacy roles {legacy_roles:?} differ from candidate roles {candidate_roles:?}"
        ));
    }
    for report in legacy.iter().chain(candidate.iter()) {
        if !report.included_once {
            return Err(format!(
                "sidecar parity failed: role {} was double counted",
                report.role
            ));
        }
    }
    Ok((legacy, candidate))
}

fn verify_plan_match(
    plan: &FixturePlan,
    legacy: &Store,
    candidate: &CompactStore,
    legacy_db: &Path,
    candidate_db: &Path,
    page_limit: usize,
) -> Result<MatchedTelemetryProfile, String> {
    let oracle = oracle_for_plan(plan)?;
    let expected = &oracle.facts;
    let legacy_verified = verify_sql_arm(ArmSql::Legacy, &legacy.connection, plan, expected)?;
    let candidate_verified = verify_sql_arm(
        ArmSql::CompactV5,
        candidate.diagnostic_connection(),
        plan,
        expected,
    )?;
    if legacy_verified.facts != candidate_verified.facts {
        return Err("legacy and candidate telemetry facts differ".to_owned());
    }
    let public_coverage = compare_public_pages(legacy, candidate, plan, expected, page_limit)?;
    let (legacy_sidecars, candidate_sidecars) = verify_sidecar_parity(legacy_db, candidate_db)?;
    let legacy_database_file_bytes = fs::metadata(legacy_db)
        .map_err(|error| format!("legacy database metadata: {error}"))?
        .len();
    let candidate_database_file_bytes = fs::metadata(candidate_db)
        .map_err(|error| format!("candidate database metadata: {error}"))?
        .len();

    let legacy_arm = arm_observation(
        "legacy_v1",
        &legacy_verified,
        legacy_database_file_bytes,
        legacy_sidecars,
        page_limit,
        &public_coverage,
    );
    let candidate_arm = arm_observation(
        "compact_v5",
        &candidate_verified,
        candidate_database_file_bytes,
        candidate_sidecars,
        page_limit,
        &public_coverage,
    );
    let payload_coverage = TelemetryPayloadCoverage {
        admitted_payload_rows: expected.payload_rows,
        admitted_payload_bytes: expected.payload_bytes,
        unsupported_payload_rows: expected.payload_rows,
        unsupported_payload_bytes: expected.payload_bytes,
        hot_payload_rows: expected.payload_rows,
        hot_payload_bytes: expected.payload_bytes,
        archived_payload_rows: 0,
        archived_payload_bytes: 0,
        dropped_payload_rows: 0,
        dropped_payload_bytes: 0,
        metadata_rows_with_payload_content: legacy_arm.metadata_rows_with_payload_content
            + candidate_arm.metadata_rows_with_payload_content,
        retained_payload_lower_bound_bytes: expected.payload_bytes,
        coverage_complete: true,
        archive_complete: expected.payload_rows == 0,
    };
    let baseline_main_database_bytes = legacy_database_file_bytes;
    let proxy_budget = baseline_main_database_bytes.saturating_mul(30) / 100;
    let exceeds_proxy_budget = expected.payload_bytes > proxy_budget;
    let measured_blocker = (expected.payload_rows > 0).then(|| {
        format!(
            "unsupported attached telemetry payload text remains hot: lower bound {} bytes across {} rows (baseline main database {} bytes; 30% main-file proxy budget {} bytes; exceeds proxy budget: {})",
            expected.payload_bytes,
            expected.payload_rows,
            baseline_main_database_bytes,
            proxy_budget,
            exceeds_proxy_budget
        )
    });
    let parity = TelemetryParityChecks {
        observations_equal: legacy_arm.observations == candidate_arm.observations
            && legacy_arm.observations == expected.observations,
        counts_equal: legacy_arm.by_kind == candidate_arm.by_kind
            && legacy_arm.payload_rows == candidate_arm.payload_rows
            && legacy_arm.payload_bytes == candidate_arm.payload_bytes,
        digests_equal: legacy_arm.fixture_digest == candidate_arm.fixture_digest
            && legacy_arm.fixture_digest == expected.fixture_digest,
        payload_digests_equal: legacy_arm.payload_digest == candidate_arm.payload_digest
            && legacy_arm.payload_digest == expected.payload_digest,
        ordering_equal: legacy_arm.public_rows == candidate_arm.public_rows,
        public_coverage_equal: legacy_arm.public_rows == public_coverage.rows,
        trace_summary_associations_equal: legacy_arm.trace_span_summary_associations
            == candidate_arm.trace_span_summary_associations
            && legacy_arm.trace_span_summary_associations
                == expected.trace_span_summary_associations,
        sidecars_equal: sidecar_roles(&legacy_arm.sidecars)
            == sidecar_roles(&candidate_arm.sidecars),
        metadata_payload_isolation: payload_coverage.metadata_rows_with_payload_content == 0,
        stored_payload_digests_verified: legacy_arm.stored_payload_digests_verified
            == candidate_arm.stored_payload_digests_verified
            && legacy_arm.stored_payload_digests_verified == expected.payload_rows,
    };
    Ok(MatchedTelemetryProfile {
        profile: oracle.profile,
        mode: oracle.mode,
        fixture_origin: plan.origin.clone(),
        seed: oracle.seed,
        sources: oracle.sources,
        source_mapping: oracle.source_mapping,
        fixture_digest: expected.fixture_digest.clone(),
        payload_digest: expected.payload_digest.clone(),
        producer_records: expected.producer_records,
        observations: expected.observations,
        distinct_scoped_events: expected.distinct_scoped_events,
        corrections: expected.corrections,
        sessions: expected.sessions,
        scoped_workers: expected.scoped_workers,
        by_kind: expected.by_kind.clone(),
        trace_span_summary_associations: expected.trace_span_summary_associations,
        payload_items: expected.payload_items,
        payload_rows: expected.payload_rows,
        payload_bytes: expected.payload_bytes,
        adjacent_timestamp_ties: expected.adjacent_timestamp_ties,
        legacy: legacy_arm,
        candidate: candidate_arm,
        public_coverage,
        payload_coverage,
        baseline_main_database_bytes,
        retained_payload_lower_bound_bytes: expected.payload_bytes,
        payload_lower_bound_exceeds_thirty_percent_baseline_main_proxy: exceeds_proxy_budget,
        measured_blocker,
        parity,
    })
}

fn sidecar_roles(reports: &[TelemetrySidecarReport]) -> BTreeSet<String> {
    reports.iter().map(|report| report.role.clone()).collect()
}

fn arm_observation(
    arm: &str,
    verified: &VerifiedArm,
    database_file_bytes: u64,
    sidecars: Vec<TelemetrySidecarReport>,
    page_limit: usize,
    public_coverage: &TelemetryPublicCoverage,
) -> TelemetryArmObservation {
    let facts = &verified.facts;
    TelemetryArmObservation {
        arm: arm.to_owned(),
        fixture_digest: facts.fixture_digest.clone(),
        payload_digest: facts.payload_digest.clone(),
        producer_records: facts.producer_records,
        observations: facts.observations,
        distinct_scoped_events: facts.distinct_scoped_events,
        corrections: facts.corrections,
        sessions: facts.sessions,
        scoped_workers: facts.scoped_workers,
        by_kind: facts.by_kind.clone(),
        trace_span_summary_associations: facts.trace_span_summary_associations,
        payload_items: facts.payload_items,
        payload_rows: facts.payload_rows,
        payload_bytes: facts.payload_bytes,
        payload_table_rows: verified.payload_table_rows,
        stored_payload_digests_verified: verified.stored_payload_digests_verified,
        metadata_rows_with_payload_content: verified.metadata_rows_with_payload_content,
        adjacent_timestamp_ties: facts.adjacent_timestamp_ties,
        pages: public_coverage.pages,
        public_rows: public_coverage.rows,
        page_limit,
        database_file_bytes,
        sidecars,
    }
}

pub(crate) fn verify_matched_profile(
    profile: &TelemetryFixtureProfile,
    legacy: &Store,
    candidate: &CompactStore,
    legacy_db: &Path,
    candidate_db: &Path,
) -> Result<MatchedTelemetryProfile, String> {
    let plan = canonical_fixture_plan(profile)?;
    verify_plan_match(
        &plan,
        legacy,
        candidate,
        legacy_db,
        candidate_db,
        D12T_SMOKE_PAGE_LIMIT,
    )
}

fn candidate_read_payload(
    candidate: &CompactStore,
    grant: &CompactContentGrant,
    selected: &TelemetryPayloadSelection,
) -> Result<Option<TelemetryPayload>, StoreError> {
    let scope = selected.binding.grant_scope()?;
    crate::v2_projections::verify_content_grant(candidate.diagnostic_connection(), &scope, grant)?;
    if candidate.history_identity()? != selected.history_identity {
        return Err(StoreError::SnapshotReplaced);
    }
    let watermark = selected.snapshot_id.watermark();
    let watermark = i64::try_from(watermark)
        .map_err(|_| StoreError::Invalid("snapshot watermark out of range"))?;
    let event_id = format!("otlp:{}:{}", selected.trace_id, selected.span_id);
    let native_source = selected
        .binding
        .native_source_id
        .as_ref()
        .map(ExtensionId::as_str);
    let payload_json: Option<String> = candidate
        .diagnostic_connection()
        .query_row(
            "SELECT p.payload_json
             FROM agenturm_telemetry_payloads AS p
             JOIN agenturm_v2_source_keys AS s ON s.source_key = p.source_key
             JOIN agenturm_observations AS o
               ON o.source_key = p.source_key AND o.event_id = p.event_id
              AND o.revision = p.revision
             LEFT JOIN agenturm_v2_session_keys AS ss
               ON ss.session_key = o.session_key AND ss.source_key = o.source_key
             JOIN agenturm_history_batches AS b ON b.sequence = p.history_sequence
             WHERE CAST(s.source_id AS TEXT) = ?1
               AND p.event_id = ?2 AND p.revision = 0 AND p.payload_json IS NOT NULL
               AND b.sequence <= ?3
               AND CAST(ss.session_id AS TEXT) = ?4
               AND o.worker_id IS ?5 AND o.turn_id IS ?6
               AND json_extract(o.kind_json, '$.kind') = 'trace_span'
               AND json_extract(o.kind_json, '$.target_source_id') IS ?7",
            params![
                selected.binding.source_id.as_str(),
                event_id,
                watermark,
                selected.session_id,
                selected.worker_id,
                selected.turn_id,
                native_source,
            ],
            |row| row.get(0),
        )
        .optional()?;
    let Some(payload_json) = payload_json else {
        return Ok(None);
    };
    let payload: TelemetryPayload =
        serde_json::from_str(&payload_json).map_err(StoreError::Serialization)?;
    payload.validate()?;
    Ok(Some(payload))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SCRATCH_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct ScratchRoot {
        path: PathBuf,
    }

    impl ScratchRoot {
        fn new(label: &str) -> Self {
            let nonce = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "agenturm-d12t-{label}-{}-{nonce}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create scratch root");
            Self { path }
        }

        fn subdir(&self, name: &str) -> PathBuf {
            let path = self.path.join(name);
            fs::create_dir_all(&path).expect("create scratch subdir");
            path
        }
    }

    impl Drop for ScratchRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn scratch_store_pair(
        root: &ScratchRoot,
        label: &str,
    ) -> (Store, CompactStore, PathBuf, PathBuf) {
        let dir = root.subdir(label);
        let legacy_db = dir.join("legacy.sqlite");
        let candidate_db = dir.join("candidate.sqlite");
        let legacy = Store::open_collector(&legacy_db).expect("open legacy store");
        let candidate = CompactStore::create_fresh_v5(&candidate_db).expect("create compact v5");
        (legacy, candidate, legacy_db, candidate_db)
    }

    fn synthetic_span_pair(
        trace_id: &str,
        index: u64,
        session: &str,
        observed_at_unix_ns: u64,
        parent: bool,
        payload: Option<TelemetryPayload>,
    ) -> Vec<ExpectedRow> {
        let span_id = canonical_span_id(index);
        let event_id = format!("otlp:{trace_id}:{span_id}");
        let identity = ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some(session.to_owned()),
            worker_id: None,
            turn_id: None,
            operation_id: None,
        };
        let span = TraceSpan {
            trace_id: trace_id.to_owned(),
            span_id: span_id.clone(),
            parent_span_id: parent.then(|| format!("{:016x}", index + 0x40)),
            target_source_id: None,
            target_operation_id: None,
            started_at_unix_ns: observed_at_unix_ns - 10,
            status: TraceStatus::Unset,
        };
        vec![
            ExpectedRow {
                observation: StoredObservation {
                    event_id: event_id.clone(),
                    revision: 0,
                    identity: identity.clone(),
                    observed_at_unix_ns,
                    kind: ObservationKind::TraceSpan(span),
                },
                payload,
            },
            ExpectedRow {
                observation: StoredObservation {
                    event_id: format!("{event_id}:summary"),
                    revision: 0,
                    identity,
                    observed_at_unix_ns,
                    kind: ObservationKind::TraceSpanSummary(TraceSpanSummary {
                        trace_id: trace_id.to_owned(),
                        span_id,
                        agent_run: false,
                        reported_error: false,
                    }),
                },
                payload: None,
            },
        ]
    }

    fn synthetic_plan(
        name: &str,
        mode: TelemetryFixtureMode,
        seed: u32,
        sources: Vec<(&str, &str, Vec<ExpectedRow>)>,
    ) -> FixturePlan {
        FixturePlan::new(
            name,
            mode,
            seed,
            "synthetic_v2_d12t",
            sources
                .into_iter()
                .map(|(source, mapping, rows)| PlannedSource {
                    name: source.to_owned(),
                    mapping: mapping.to_owned(),
                    rows,
                })
                .collect(),
        )
        .expect("synthetic plan")
    }

    fn sentinel_payload(input: &str, output: &str) -> TelemetryPayload {
        TelemetryPayload {
            input: Some(input.to_owned()),
            output: Some(output.to_owned()),
        }
    }

    fn first_observation_selection(
        store: &Store,
        candidate: &CompactStore,
        source: &str,
        session: &str,
        trace_id: &str,
        span_id: &str,
    ) -> (TelemetryPayloadSelection, TelemetryPayloadSelection) {
        let legacy_page = store
            .query_observations(&ObservationQuery::latest(8))
            .expect("legacy first page");
        let candidate_page = candidate
            .query_observations(&ObservationQuery::latest(8))
            .expect("candidate first page");
        let binding = telemetry_binding(source).expect("valid synthetic binding");
        let legacy_selection = TelemetryPayloadSelection {
            history_identity: store.history_identity().expect("legacy identity"),
            binding: binding.clone(),
            trace_id: trace_id.to_owned(),
            span_id: span_id.to_owned(),
            session_id: session.to_owned(),
            turn_id: None,
            worker_id: None,
            snapshot_id: legacy_page.snapshot_id,
        };
        let candidate_selection = TelemetryPayloadSelection {
            history_identity: candidate.history_identity().expect("candidate identity"),
            binding,
            trace_id: trace_id.to_owned(),
            span_id: span_id.to_owned(),
            session_id: session.to_owned(),
            turn_id: None,
            worker_id: None,
            snapshot_id: candidate_page.snapshot_id,
        };
        (legacy_selection, candidate_selection)
    }

    fn full_profile_report(
        profile: TelemetryFixtureProfile,
        root: &ScratchRoot,
    ) -> MatchedTelemetryProfile {
        let label = profile.name;
        let (mut legacy, mut candidate, legacy_db, candidate_db) = scratch_store_pair(root, label);
        populate_legacy_profile(&profile, &mut legacy).expect("populate legacy arm");
        populate_candidate_profile(&profile, &mut candidate).expect("populate candidate arm");
        verify_matched_profile(&profile, &legacy, &candidate, &legacy_db, &candidate_db)
            .expect("verify matched telemetry profile")
    }

    #[test]
    #[ignore = "full-size canonical A01 telemetry and payload fixtures"]
    fn v2_d12t_full() {
        let root = ScratchRoot::new("full");
        for profile in matched_telemetry_profiles() {
            let report = full_profile_report(profile.clone(), &root);
            assert_eq!(report.profile, profile.name);
            assert_eq!(report.seed, D12T_SEED);
            assert_eq!(report.legacy.observations, report.candidate.observations);
            assert_eq!(
                report.legacy.producer_records,
                report.candidate.producer_records
            );
            assert_eq!(
                report.legacy.fixture_digest,
                report.candidate.fixture_digest
            );
            assert_eq!(
                report.legacy.payload_digest,
                report.candidate.payload_digest
            );
            assert_eq!(
                report.legacy.trace_span_summary_associations,
                report.candidate.trace_span_summary_associations
            );
            assert_eq!(
                report.legacy.stored_payload_digests_verified,
                report.payload_rows
            );
            assert_eq!(
                report.candidate.stored_payload_digests_verified,
                report.payload_rows
            );
            assert_eq!(report.legacy.pages, report.candidate.pages);
            assert_eq!(report.public_coverage.rows, report.observations);
            assert!(report.parity.observations_equal);
            assert!(report.parity.counts_equal);
            assert!(report.parity.digests_equal);
            assert!(report.parity.payload_digests_equal);
            assert!(report.parity.ordering_equal);
            assert!(report.parity.public_coverage_equal);
            assert!(report.parity.trace_summary_associations_equal);
            assert!(report.parity.sidecars_equal);
            assert!(report.parity.metadata_payload_isolation);
            assert!(report.parity.stored_payload_digests_verified);
            assert!(report.payload_coverage.coverage_complete);
            assert_eq!(report.payload_coverage.dropped_payload_rows, 0);
            assert_eq!(report.payload_coverage.archived_payload_rows, 0);
            assert_eq!(
                report.payload_coverage.unsupported_payload_rows,
                report.payload_rows
            );
            assert_eq!(
                report.payload_coverage.unsupported_payload_bytes,
                report.payload_bytes
            );
            assert_eq!(
                report.payload_coverage.hot_payload_rows,
                report.payload_rows
            );
            assert_eq!(
                report.payload_coverage.hot_payload_bytes,
                report.payload_bytes
            );
            match profile.name {
                "telemetry-heavy" => {
                    assert_eq!(report.producer_records, 100_000);
                    assert_eq!(report.observations, 150_000);
                    assert_eq!(report.distinct_scoped_events, 150_000);
                    assert_eq!(report.corrections, 0);
                    assert_eq!(report.sessions, 200);
                    assert_eq!(report.scoped_workers, 0);
                    assert_eq!(
                        report.by_kind,
                        BTreeMap::from([
                            ("metric_point".to_owned(), 50_000),
                            ("trace_span".to_owned(), 50_000),
                            ("trace_span_summary".to_owned(), 50_000),
                        ])
                    );
                    assert_eq!(report.trace_span_summary_associations, 50_000);
                    assert_eq!(report.fixture_digest, TELEMETRY_HEAVY_DIGEST);
                    assert_eq!(report.payload_rows, 0);
                    assert_eq!(report.payload_bytes, 0);
                    assert_eq!(report.payload_items, 0);
                    assert_eq!(report.adjacent_timestamp_ties, 87_500);
                    assert!(report.measured_blocker.is_none());
                    assert!(report.payload_coverage.archive_complete);
                    assert!(report.retained_payload_lower_bound_bytes == 0);
                    assert!(!report.payload_lower_bound_exceeds_thirty_percent_baseline_main_proxy);
                }
                "payload-heavy" => {
                    assert_eq!(report.producer_records, 4_000);
                    assert_eq!(report.observations, 8_000);
                    assert_eq!(report.distinct_scoped_events, 8_000);
                    assert_eq!(report.corrections, 0);
                    assert_eq!(report.sessions, 200);
                    assert_eq!(report.scoped_workers, 0);
                    assert_eq!(
                        report.by_kind,
                        BTreeMap::from([
                            ("trace_span".to_owned(), 4_000),
                            ("trace_span_summary".to_owned(), 4_000),
                        ])
                    );
                    assert_eq!(report.trace_span_summary_associations, 4_000);
                    assert_eq!(report.fixture_digest, PAYLOAD_HEAVY_DIGEST);
                    assert_eq!(report.payload_rows, 4_000);
                    assert_eq!(report.payload_bytes, 16_384_000);
                    assert_eq!(report.payload_items, 2_000);
                    assert_eq!(report.adjacent_timestamp_ties, 7_000);
                    assert_eq!(report.payload_coverage.admitted_payload_rows, 4_000);
                    assert_eq!(report.payload_coverage.admitted_payload_bytes, 16_384_000);
                    assert_eq!(report.retained_payload_lower_bound_bytes, 16_384_000);
                    assert!(report.payload_lower_bound_exceeds_thirty_percent_baseline_main_proxy);
                    assert!(!report.payload_coverage.archive_complete);
                    assert!(report.measured_blocker.is_some());
                    assert!(
                        report
                            .measured_blocker
                            .as_ref()
                            .expect("blocker")
                            .contains("unsupported attached telemetry payload text")
                    );
                    let first_payload = payload_text(D12T_SEED, 0, "input");
                    let encoded = serde_json::to_string(&report).expect("serialize report");
                    assert!(!encoded.contains(&first_payload));
                }
                other => panic!("unexpected profile {other}"),
            }
            let report_json = serde_json::to_string_pretty(&report).expect("serialize report");
            println!("v2_d12t_full {}:\n{report_json}", profile.name);
        }
    }

    #[test]
    fn v2_d12t_payload() {
        let root = ScratchRoot::new("payload");
        let trace_id = "77777777777777777777777777777777";
        let session = "session-0000";
        let at = BASE_TIME_NS + 100;
        let sentinel_input = "PRIVATE-D12T-PAYLOAD-SENTINEL-INPUT";
        let sentinel_output = "PRIVATE-D12T-PAYLOAD-SENTINEL-OUTPUT";
        let attached = sentinel_payload(sentinel_input, sentinel_output);
        let legacy_plan = synthetic_plan(
            "d12t-payload-attached",
            TelemetryFixtureMode::PayloadHeavy,
            D12T_SEED,
            vec![(
                "otlp.d12t-payload",
                "fixture.storage-a",
                synthetic_span_pair(trace_id, 0, session, at, true, Some(attached.clone())),
            )],
        );
        let missing_attachment_plan = synthetic_plan(
            "d12t-payload-missing",
            TelemetryFixtureMode::PayloadHeavy,
            D12T_SEED,
            vec![(
                "otlp.d12t-payload",
                "fixture.storage-a",
                synthetic_span_pair(trace_id, 0, session, at, true, None),
            )],
        );
        let (mut legacy, mut candidate, legacy_db, candidate_db) =
            scratch_store_pair(&root, "attachment");
        populate_plan(&mut legacy, &legacy_plan).expect("populate legacy attachment");
        populate_plan(&mut candidate, &missing_attachment_plan)
            .expect("populate candidate without attachment");
        let error = verify_plan_match(
            &legacy_plan,
            &legacy,
            &candidate,
            &legacy_db,
            &candidate_db,
            D12T_SMOKE_PAGE_LIMIT,
        )
        .expect_err("missing provider attachment must fail payload parity");
        assert!(
            error.to_lowercase().contains("payload"),
            "expected payload parity failure, got {error}"
        );
        assert!(
            error.to_lowercase().contains("digest") || error.to_lowercase().contains("rows"),
            "expected payload count or digest failure, got {error}"
        );
        drop(candidate);
        drop(legacy);

        let sidecar_root = root.subdir("sidecar");
        let legacy_dir = sidecar_root.join("legacy");
        let candidate_dir = sidecar_root.join("candidate");
        fs::create_dir_all(&legacy_dir).expect("legacy fake sidecar dir");
        fs::create_dir_all(&candidate_dir).expect("candidate fake sidecar dir");
        let db_name = "history.sqlite";
        let lock_name = format!(".{db_name}.agenturm-writer.lock");
        for suffix in [
            db_name,
            "history.sqlite-wal",
            "history.sqlite-shm",
            &lock_name,
        ] {
            let mut file = File::create(legacy_dir.join(suffix)).expect("write legacy sidecar");
            file.write_all(b"fixture").expect("write legacy bytes");
        }
        for suffix in [db_name, "history.sqlite-wal", &lock_name] {
            let mut file =
                File::create(candidate_dir.join(suffix)).expect("write candidate sidecar");
            file.write_all(b"fixture").expect("write candidate bytes");
        }
        let error = verify_sidecar_parity(&legacy_dir.join(db_name), &candidate_dir.join(db_name))
            .expect_err("missing shm sidecar must fail parity");
        assert!(
            error.to_lowercase().contains("sidecar"),
            "expected sidecar parity failure, got {error}"
        );
        assert!(
            error.contains("shm"),
            "expected missing shm role, got {error}"
        );
    }

    #[test]
    fn v2_d12t_revoked() {
        let root = ScratchRoot::new("revoked");
        let trace_id = "88888888888888888888888888888888";
        let session = "session-0000";
        let at = BASE_TIME_NS + 200;
        let sentinel_input = "PRIVATE-D12T-REVOKED-SENTINEL-INPUT";
        let sentinel_output = "PRIVATE-D12T-REVOKED-SENTINEL-OUTPUT";
        let plan = synthetic_plan(
            "d12t-revoked",
            TelemetryFixtureMode::PayloadHeavy,
            D12T_SEED,
            vec![(
                "otlp.d12t-revoked",
                "fixture.storage-a",
                synthetic_span_pair(
                    trace_id,
                    0,
                    session,
                    at,
                    false,
                    Some(sentinel_payload(sentinel_input, sentinel_output)),
                ),
            )],
        );
        let (mut legacy, mut candidate, legacy_db, candidate_db) =
            scratch_store_pair(&root, "revoked");
        populate_plan(&mut legacy, &plan).expect("populate legacy revoked fixture");
        populate_plan(&mut candidate, &plan).expect("populate candidate revoked fixture");
        let before = verify_plan_match(
            &plan,
            &legacy,
            &candidate,
            &legacy_db,
            &candidate_db,
            D12T_SMOKE_PAGE_LIMIT,
        )
        .expect("pre-revocation parity");
        let before_json = serde_json::to_string(&before).expect("serialize pre-revocation report");
        assert!(!before_json.contains(sentinel_input));
        assert!(!before_json.contains(sentinel_output));

        let (legacy_selection, candidate_selection) = first_observation_selection(
            &legacy,
            &candidate,
            "otlp.d12t-revoked",
            session,
            trace_id,
            "0000000000000001",
        );
        let binding = telemetry_binding("otlp.d12t-revoked").expect("binding");
        let scope = binding.grant_scope().expect("grant scope");
        let _legacy_grant = legacy.grant_content(&scope).expect("grant legacy scope");
        let candidate_grant = candidate
            .grant_evidence_content(&scope)
            .expect("grant candidate scope");
        let legacy_authorized = legacy
            .with_telemetry_payload(&legacy_selection, |payload| {
                (payload.input.clone(), payload.output.clone())
            })
            .expect("legacy authorized read")
            .expect("legacy payload present");
        assert_eq!(
            legacy_authorized,
            (
                Some(sentinel_input.to_owned()),
                Some(sentinel_output.to_owned())
            )
        );
        let candidate_authorized =
            candidate_read_payload(&candidate, &candidate_grant, &candidate_selection)
                .expect("candidate authorized read")
                .expect("candidate payload present");
        assert_eq!(candidate_authorized.input.as_deref(), Some(sentinel_input));
        assert_eq!(
            candidate_authorized.output.as_deref(),
            Some(sentinel_output)
        );
        assert_eq!(
            candidate_authorized,
            sentinel_payload(sentinel_input, sentinel_output)
        );

        assert!(
            legacy
                .revoke_bound_content(&scope)
                .expect("revoke legacy scope")
        );
        assert!(
            candidate
                .revoke_evidence_content(&scope)
                .expect("revoke candidate scope")
        );
        let legacy_denial = legacy
            .with_telemetry_payload(&legacy_selection, |payload| payload.input.clone())
            .expect_err("revoked legacy grant must be denied");
        assert!(matches!(legacy_denial, StoreError::StaleContentGrant));
        assert!(!format!("{legacy_denial:?}").contains(sentinel_input));
        assert!(!format!("{legacy_denial:?}").contains(sentinel_output));
        let candidate_denial =
            candidate_read_payload(&candidate, &candidate_grant, &candidate_selection)
                .expect_err("revoked candidate grant must be denied");
        assert!(matches!(candidate_denial, StoreError::StaleContentGrant));
        assert!(!format!("{candidate_denial:?}").contains(sentinel_input));
        assert!(!format!("{candidate_denial:?}").contains(sentinel_output));

        let after = verify_plan_match(
            &plan,
            &legacy,
            &candidate,
            &legacy_db,
            &candidate_db,
            D12T_SMOKE_PAGE_LIMIT,
        )
        .expect("post-revocation parity report");
        assert_eq!(after.payload_coverage.metadata_rows_with_payload_content, 0);
        let after_json = serde_json::to_string(&after).expect("serialize revoked report");
        assert!(!after_json.contains(sentinel_input));
        assert!(!after_json.contains(sentinel_output));
        let public_page = legacy
            .query_observations(&ObservationQuery::latest(8))
            .expect("legacy public page");
        let public_json = serde_json::to_string(&public_page).expect("serialize public page");
        assert!(!public_json.contains(sentinel_input));
        assert!(!public_json.contains(sentinel_output));
    }

    #[test]
    fn v2_d12t_scope() {
        let root = ScratchRoot::new("scope");
        let trace_id = "99999999999999999999999999999999";
        let session = "session-0000";
        let at = BASE_TIME_NS + 300;
        let sentinel_a_input = "PRIVATE-D12T-SCOPE-ALPHA-INPUT";
        let sentinel_a_output = "PRIVATE-D12T-SCOPE-ALPHA-OUTPUT";
        let sentinel_b_input = "PRIVATE-D12T-SCOPE-BETA-INPUT";
        let sentinel_b_output = "PRIVATE-D12T-SCOPE-BETA-OUTPUT";
        let source_a = "otlp.d12t-scope-a";
        let source_b = "otlp.d12t-scope-b";
        let plan = synthetic_plan(
            "d12t-scope",
            TelemetryFixtureMode::PayloadHeavy,
            D12T_SEED,
            vec![
                (
                    source_a,
                    "fixture.storage-a",
                    synthetic_span_pair(
                        trace_id,
                        0,
                        session,
                        at,
                        false,
                        Some(sentinel_payload(sentinel_a_input, sentinel_a_output)),
                    ),
                ),
                (
                    source_b,
                    "fixture.storage-a",
                    synthetic_span_pair(
                        trace_id,
                        0,
                        session,
                        at,
                        false,
                        Some(sentinel_payload(sentinel_b_input, sentinel_b_output)),
                    ),
                ),
            ],
        );
        let (mut legacy, mut candidate, legacy_db, candidate_db) =
            scratch_store_pair(&root, "scope");
        populate_plan(&mut legacy, &plan).expect("populate legacy scope fixture");
        populate_plan(&mut candidate, &plan).expect("populate candidate scope fixture");
        let matched = verify_plan_match(
            &plan,
            &legacy,
            &candidate,
            &legacy_db,
            &candidate_db,
            D12T_SMOKE_PAGE_LIMIT,
        )
        .expect("scope fixture parity");
        let matched_json = serde_json::to_string(&matched).expect("serialize scope report");
        assert!(!matched_json.contains(sentinel_a_input));
        assert!(!matched_json.contains(sentinel_a_output));
        assert!(!matched_json.contains(sentinel_b_input));
        assert!(!matched_json.contains(sentinel_b_output));
        assert_eq!(
            matched.source_mapping.get(source_a).map(String::as_str),
            Some("fixture.storage-a")
        );
        assert_eq!(
            matched.source_mapping.get(source_b).map(String::as_str),
            Some("fixture.storage-a")
        );
        assert_eq!(matched.payload_rows, 2);

        let (legacy_a, candidate_a) = first_observation_selection(
            &legacy,
            &candidate,
            source_a,
            session,
            trace_id,
            "0000000000000001",
        );
        let (legacy_b, candidate_b) = first_observation_selection(
            &legacy,
            &candidate,
            source_b,
            session,
            trace_id,
            "0000000000000001",
        );
        let binding_a = telemetry_binding(source_a).expect("binding a");
        let binding_b = telemetry_binding(source_b).expect("binding b");
        let scope_a = binding_a.grant_scope().expect("scope a");
        let scope_b = binding_b.grant_scope().expect("scope b");
        assert_ne!(scope_a, scope_b);

        // Metadata-only grants are a separate typed scope and cannot disclose
        // attached telemetry payload text or authorize payload reads.
        let metadata_scope = MetadataGrantScope::new(
            binding_a.source_id.clone(),
            MetadataGrantKind::TraceSpan,
            scope_a.source_fingerprint(),
        );
        let _metadata_grant = candidate
            .grant_evidence_metadata(&metadata_scope)
            .expect("metadata grant persists");
        let stale_candidate_grant = candidate
            .grant_evidence_content(&scope_a)
            .expect("grant candidate a");
        assert!(
            candidate
                .revoke_evidence_content(&scope_a)
                .expect("revoke candidate a")
        );
        let metadata_only_denial =
            candidate_read_payload(&candidate, &stale_candidate_grant, &candidate_a)
                .expect_err("metadata grant must not authorize payload disclosure");
        assert!(matches!(
            metadata_only_denial,
            StoreError::StaleContentGrant
        ));
        assert!(!format!("{metadata_only_denial:?}").contains(sentinel_a_input));

        let legacy_grant_a = legacy.grant_content(&scope_a).expect("grant legacy a");
        let candidate_grant_a = candidate
            .grant_evidence_content(&scope_a)
            .expect("grant candidate a again");

        // Matching event/session/span IDs from source B cannot be opened with
        // source A's grant or selection binding on either arm.
        let legacy_denied_b = legacy
            .with_telemetry_payload(&legacy_b, |payload| payload.input.clone())
            .expect_err("unleased source B must not read with only source A granted");
        assert!(matches!(legacy_denied_b, StoreError::StaleContentGrant));
        let candidate_denied_b =
            candidate_read_payload(&candidate, &candidate_grant_a, &candidate_b)
                .expect_err("source A grant must not read matching IDs from source B");
        assert!(matches!(candidate_denied_b, StoreError::StaleContentGrant));
        for denial in [&legacy_denied_b, &candidate_denied_b] {
            let rendered = format!("{denial:?}");
            assert!(!rendered.contains(sentinel_a_input));
            assert!(!rendered.contains(sentinel_b_input));
        }

        let legacy_grant_b = legacy.grant_content(&scope_b).expect("grant legacy b");
        let candidate_grant_b = candidate
            .grant_evidence_content(&scope_b)
            .expect("grant candidate b");

        let legacy_read_a = legacy
            .with_telemetry_payload(&legacy_a, |payload| {
                payload.input.clone().unwrap_or_default()
            })
            .expect("legacy read a")
            .expect("legacy payload a");
        assert_eq!(legacy_read_a, sentinel_a_input);
        let candidate_read_a = candidate_read_payload(&candidate, &candidate_grant_a, &candidate_a)
            .expect("candidate read a")
            .expect("candidate payload a");
        assert_eq!(candidate_read_a.input.as_deref(), Some(sentinel_a_input));
        assert_ne!(candidate_read_a.input.as_deref(), Some(sentinel_b_input));

        let legacy_read_b = legacy
            .with_telemetry_payload(&legacy_b, |payload| {
                payload.input.clone().unwrap_or_default()
            })
            .expect("legacy read b")
            .expect("legacy payload b");
        assert_eq!(legacy_read_b, sentinel_b_input);
        let candidate_read_b = candidate_read_payload(&candidate, &candidate_grant_b, &candidate_b)
            .expect("candidate read b")
            .expect("candidate payload b");
        assert_eq!(candidate_read_b.input.as_deref(), Some(sentinel_b_input));
        assert_ne!(candidate_read_b.input.as_deref(), Some(sentinel_a_input));

        let cross_candidate_grant =
            candidate_read_payload(&candidate, &candidate_grant_a, &candidate_b)
                .expect_err("source A grant must not read source B");
        assert!(matches!(
            cross_candidate_grant,
            StoreError::StaleContentGrant
        ));

        // Revoke only source A; source B remains independently readable, and
        // source A's old grant cannot cross-source.
        assert!(
            candidate
                .revoke_evidence_content(&scope_a)
                .expect("revoke candidate a")
        );
        assert!(
            legacy
                .revoke_bound_content(&scope_a)
                .expect("revoke legacy a")
        );
        let denied_a = candidate_read_payload(&candidate, &candidate_grant_a, &candidate_a)
            .expect_err("revoked source A candidate");
        assert!(matches!(denied_a, StoreError::StaleContentGrant));
        let cross_revoked = candidate_read_payload(&candidate, &candidate_grant_a, &candidate_b)
            .expect_err("revoked source A grant cannot cross to source B");
        assert!(matches!(cross_revoked, StoreError::StaleContentGrant));
        let denied_legacy_a = legacy
            .with_telemetry_payload(&legacy_a, |payload| payload.input.clone())
            .expect_err("revoked source A legacy");
        assert!(matches!(denied_legacy_a, StoreError::StaleContentGrant));
        let still_b = candidate_read_payload(&candidate, &candidate_grant_b, &candidate_b)
            .expect("source B candidate remains authorized")
            .expect("source B payload present");
        assert_eq!(still_b.input.as_deref(), Some(sentinel_b_input));
        let still_legacy_b = legacy
            .with_telemetry_payload(&legacy_b, |payload| payload.input.clone())
            .expect("source B legacy remains authorized")
            .expect("source B payload present");
        assert_eq!(still_legacy_b.as_deref(), Some(sentinel_b_input));

        let public_page = candidate
            .query_observations(&ObservationQuery::latest(16))
            .expect("candidate public page");
        let public_json = serde_json::to_string(&public_page).expect("serialize public page");
        for sentinel in [
            sentinel_a_input,
            sentinel_a_output,
            sentinel_b_input,
            sentinel_b_output,
        ] {
            assert!(!public_json.contains(sentinel));
        }
        let final_report = verify_plan_match(
            &plan,
            &legacy,
            &candidate,
            &legacy_db,
            &candidate_db,
            D12T_SMOKE_PAGE_LIMIT,
        )
        .expect("post-scope parity");
        let final_json = serde_json::to_string(&final_report).expect("serialize final report");
        for sentinel in [
            sentinel_a_input,
            sentinel_a_output,
            sentinel_b_input,
            sentinel_b_output,
        ] {
            assert!(!final_json.contains(sentinel));
        }
        let _ = (legacy_grant_a, legacy_grant_b);
    }
}
