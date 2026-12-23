//! D12U synthetic usage fixtures for archive qualification.
//!
//! These fixtures reproduce the frozen A01 producer inputs with deterministic
//! IDs, identities, revisions and logical digests. They are test-only and are
//! admitted through the normal legacy V1 and compact-V5 batch APIs.

use crate::usage_history::{UsageHistoryPage, UsageHistoryQuery};
use crate::{
    CompactStore, ExtensionId, ObservationBatch, ObservationIdentity, ObservationKind, Store,
    StoredObservation, StoredScope,
};
use rusqlite::Connection;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;

#[cfg(test)]
#[path = "../history_compactor.rs"]
#[allow(dead_code)]
mod history_compactor;

pub(crate) const USAGE_FIXTURE_SEED: u64 = 35_035;
pub(crate) const USAGE_FIXTURE_SOURCE_IDS: [&str; 2] = ["fixture.storage-a", "fixture.storage-b"];
pub(crate) const USAGE_FIXTURE_BASE_TIME_NS: u64 = 1_700_000_000_000_000_000;
pub(crate) const USAGE_FIXTURE_DAY_NS: u64 = 86_400_000_000_000;
const REVISION_INTERVAL: usize = 257;
const USAGE_DEFAULT_REPORT_LIMIT: usize = 16_384;
const MAX_USAGE_FIXTURE_BATCH_ROWS: usize = 2_048;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct UsageFixtureProfile {
    pub(crate) name: &'static str,
    pub(crate) mode: &'static str,
    pub(crate) observations: usize,
    pub(crate) sessions: usize,
    pub(crate) expected_digest: &'static str,
    pub(crate) expected_distinct_events: usize,
    pub(crate) expected_corrections: usize,
    pub(crate) expected_sessions: usize,
    pub(crate) expected_workers: usize,
    pub(crate) expected_ties: usize,
    pub(crate) expected_shared_sessions: usize,
    pub(crate) expected_long_event_id_bytes: usize,
    pub(crate) expected_long_session_id_bytes: usize,
}

pub(crate) const USAGE_FIXTURE_PROFILES: [UsageFixtureProfile; 4] = [
    UsageFixtureProfile {
        name: "tiny",
        mode: "usage",
        observations: 1_000,
        sessions: 10,
        expected_digest: "6e4e00c08e2ec32788b8a605dc8f1cb2f804389ec399f8bd636c9a351f874ea2",
        expected_distinct_events: 998,
        expected_corrections: 2,
        expected_sessions: 10,
        expected_workers: 30,
        expected_ties: 750,
        expected_shared_sessions: 5,
        expected_long_event_id_bytes: 0,
        expected_long_session_id_bytes: 0,
    },
    UsageFixtureProfile {
        name: "standard",
        mode: "usage",
        observations: 20_000,
        sessions: 200,
        expected_digest: "6dff434cc11573f83ac8b471ac42819eb0ce3b147f250eba45a96b6703be29e5",
        expected_distinct_events: 19_924,
        expected_corrections: 76,
        expected_sessions: 200,
        expected_workers: 150,
        expected_ties: 15_000,
        expected_shared_sessions: 100,
        expected_long_event_id_bytes: 0,
        expected_long_session_id_bytes: 0,
    },
    UsageFixtureProfile {
        name: "large",
        mode: "usage",
        observations: 1_000_000,
        sessions: 2_000,
        expected_digest: "0efa9ed8eae8981395fd1b69ac00cb0817614c679667a9a817940a46da4d29a2",
        expected_distinct_events: 996_110,
        expected_corrections: 3_890,
        expected_sessions: 2_000,
        expected_workers: 1_500,
        expected_ties: 750_000,
        expected_shared_sessions: 1_000,
        expected_long_event_id_bytes: 0,
        expected_long_session_id_bytes: 0,
    },
    UsageFixtureProfile {
        name: "long-id",
        mode: "long-id",
        observations: 20_000,
        sessions: 200,
        expected_digest: "98612220c8564644da558516ed0f2ed7ae3fed9d60622d7c673133311d20e19e",
        expected_distinct_events: 20_000,
        expected_corrections: 0,
        expected_sessions: 200,
        expected_workers: 150,
        expected_ties: 15_000,
        expected_shared_sessions: 100,
        expected_long_event_id_bytes: 255,
        expected_long_session_id_bytes: 511,
    },
];

impl UsageFixtureProfile {
    pub(crate) fn is_long_id(self) -> bool {
        matches!(self.mode, "long-id")
    }

    pub(crate) const fn per_source_observations(self) -> usize {
        self.observations / 2
    }

    pub(crate) const fn per_source_sessions(self) -> usize {
        self.sessions / 2
    }

    pub(crate) fn salt(self) -> u64 {
        let digest = Sha256::digest(USAGE_FIXTURE_SEED.to_string().as_bytes());
        u64::from_be_bytes(digest[..8].try_into().expect("sha256 prefix"))
    }

    pub(crate) fn event_prefix(self) -> String {
        if self.is_long_id() {
            let mut prefix = String::from("fixture-event-");
            prefix.push_str(&"e".repeat(255 - prefix.len() - 9));
            prefix
        } else {
            String::from("fixture-event-")
        }
    }

    pub(crate) fn session_id(self, index: usize) -> String {
        let mut id = if self.is_long_id() {
            let mut prefix = String::from("session-");
            prefix.push_str(&"s".repeat(511 - prefix.len() - 4));
            prefix
        } else {
            String::from("session-")
        };
        use std::fmt::Write as _;
        write!(&mut id, "{index:04}").expect("session index formatting");
        id
    }

    pub(crate) fn batches(self, limits: UsageFixtureLimits) -> UsageFixtureBatchIter {
        assert!(limits.batch_rows > 0, "batch row limit must be positive");
        assert!(
            limits.batch_rows <= MAX_USAGE_FIXTURE_BATCH_ROWS,
            "batch row limit exceeds ObservationBatch maximum"
        );
        assert!(limits.page_rows > 0, "page row limit must be positive");
        UsageFixtureBatchIter {
            profile: self,
            limits,
            salt: self.salt(),
            event_prefix: self.event_prefix(),
            source_index: 0,
            number: 0,
            source_cursor: None,
            emitted_batches: 0,
            emitted_rows: 0,
        }
    }

    pub(crate) fn stream_oracle(self) -> UsageFixtureOracle {
        stream_usage_fixture_oracle(self)
    }

    pub(crate) fn archive_measurement(self) -> ArchiveFixtureMeasurement {
        ArchiveFixtureMeasurement {
            profile: self.name,
            fixture: self.mode,
            fixture_digest: self.expected_digest,
            observations: self.observations,
            status: "blocked: composed archive reader unavailable",
        }
    }

    pub(crate) fn query_end_unix_ns(self) -> u64 {
        (USAGE_FIXTURE_BASE_TIME_NS / USAGE_FIXTURE_DAY_NS + 1) * USAGE_FIXTURE_DAY_NS
    }

    pub(crate) fn fixture_day_index(self) -> usize {
        let end_day = self.query_end_unix_ns() / USAGE_FIXTURE_DAY_NS;
        let row_day = (USAGE_FIXTURE_BASE_TIME_NS + USAGE_FIXTURE_SEED) / USAGE_FIXTURE_DAY_NS;
        (row_day - (end_day - (7 - 1))) as usize
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct UsageFixtureLimits {
    pub(crate) batch_rows: usize,
    pub(crate) page_rows: usize,
}

impl Default for UsageFixtureLimits {
    fn default() -> Self {
        Self {
            batch_rows: 257,
            page_rows: 128,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct UsageFixtureBatchReceipt {
    pub(crate) profile: &'static str,
    pub(crate) source_id: &'static str,
    pub(crate) batch_index: usize,
    pub(crate) first_row: usize,
    pub(crate) row_count: usize,
    pub(crate) first_event_id: Option<String>,
    pub(crate) last_event_id: Option<String>,
    pub(crate) expected_cursor: Option<String>,
    pub(crate) next_cursor: String,
    pub(crate) request_id: String,
}

pub(crate) struct UsageFixtureBatch {
    pub(crate) receipt: UsageFixtureBatchReceipt,
    pub(crate) batch: ObservationBatch,
}

pub(crate) struct UsageFixtureBatchIter {
    profile: UsageFixtureProfile,
    limits: UsageFixtureLimits,
    salt: u64,
    event_prefix: String,
    source_index: usize,
    number: usize,
    source_cursor: Option<String>,
    emitted_batches: usize,
    emitted_rows: usize,
}

impl Iterator for UsageFixtureBatchIter {
    type Item = UsageFixtureBatch;

    fn next(&mut self) -> Option<Self::Item> {
        if self.source_index >= USAGE_FIXTURE_SOURCE_IDS.len() {
            return None;
        }
        let source_id = USAGE_FIXTURE_SOURCE_IDS[self.source_index];
        let remaining = self.profile.per_source_observations() - self.number;
        let count = remaining.min(self.limits.batch_rows);
        let start = self.number;
        let end = start + count;
        let expected_cursor = self.source_cursor.clone();
        let next_cursor = format!("fixture:{}:{}", self.source_index, end);
        let mut observations = Vec::with_capacity(count);
        for number in start..end {
            observations.push(project_usage_observation(
                self.profile,
                self.salt,
                &self.event_prefix,
                number,
            ));
        }
        let first_event_id = observations.first().map(|row| row.event_id.clone());
        let last_event_id = observations.last().map(|row| row.event_id.clone());
        let batch = ObservationBatch::new_deterministic(
            source_id,
            expected_cursor.clone(),
            next_cursor.clone(),
            observations,
        )
        .expect("synthetic usage batch satisfies admission bounds");
        let receipt = UsageFixtureBatchReceipt {
            profile: self.profile.name,
            source_id,
            batch_index: self.emitted_batches,
            first_row: self.emitted_rows,
            row_count: count,
            first_event_id,
            last_event_id,
            expected_cursor,
            next_cursor: next_cursor.clone(),
            request_id: batch.request_id.clone(),
        };
        self.emitted_batches += 1;
        self.emitted_rows += count;
        self.number = end;
        if self.number == self.profile.per_source_observations() {
            self.source_index += 1;
            self.number = 0;
            self.source_cursor = None;
        } else {
            self.source_cursor = Some(next_cursor);
        }
        Some(UsageFixtureBatch { receipt, batch })
    }
}

fn project_usage_observation(
    profile: UsageFixtureProfile,
    salt: u64,
    event_prefix: &str,
    number: usize,
) -> StoredObservation {
    let revision = usize::from(profile.mode == "usage" && number % REVISION_INTERVAL == 256);
    let anchor = number - revision;
    let event_id = format!("{event_prefix}{:09}", anchor);
    let session_index = anchor % profile.per_source_sessions();
    let session_id = profile.session_id(session_index);
    let worker_id = anchor
        .is_multiple_of(4)
        .then(|| format!("synthetic-worker-{}", anchor % 3));
    let value = (salt + number as u64) % 4093;
    StoredObservation {
        event_id,
        revision: revision as u32,
        identity: ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some(session_id),
            worker_id,
            turn_id: None,
            operation_id: None,
        },
        observed_at_unix_ns: USAGE_FIXTURE_BASE_TIME_NS + USAGE_FIXTURE_SEED + (anchor as u64) / 4,
        kind: ObservationKind::Usage {
            input_tokens: Some(value),
            output_tokens: Some(1),
            cache_read_tokens: None,
            cache_write_tokens: None,
            total_tokens: None,
        },
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct UsageSessionOracle {
    pub(crate) source_id: &'static str,
    pub(crate) session_id: String,
    pub(crate) reports: usize,
    pub(crate) input_tokens: u128,
    pub(crate) output_tokens: u128,
}

#[derive(Clone, Debug)]
pub(crate) struct UsageFixtureOracle {
    pub(crate) profile: UsageFixtureProfile,
    pub(crate) stats: UsageProjectionStats,
    pub(crate) logical_sha256: String,
    pub(crate) sessions: Vec<UsageSessionOracle>,
    pub(crate) total_reports: usize,
    pub(crate) total_input_tokens: u128,
    pub(crate) total_output_tokens: u128,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct UsageProjectionStats {
    pub(crate) observations: usize,
    pub(crate) distinct_events: usize,
    pub(crate) corrections: usize,
    pub(crate) revision_zero: usize,
    pub(crate) revision_one: usize,
    pub(crate) sessions: usize,
    pub(crate) workers: usize,
    pub(crate) ties: usize,
    pub(crate) shared_sessions: usize,
    pub(crate) long_event_id_bytes: usize,
    pub(crate) long_session_id_bytes: usize,
}

impl UsageFixtureOracle {
    pub(crate) fn session(&self, source_id: &str, session_id: &str) -> Option<&UsageSessionOracle> {
        self.sessions
            .iter()
            .find(|row| row.source_id == source_id && row.session_id == session_id)
    }

    pub(crate) fn default_query_is_complete(&self) -> bool {
        self.total_reports <= USAGE_DEFAULT_REPORT_LIMIT
    }
}

struct DigestAccumulator {
    digest: Sha256,
    canonical_source: Option<(String, String)>,
    previous_event_id: Option<String>,
    previous_revision: Option<u32>,
    previous_time: Option<u64>,
    observations: usize,
    distinct_events: usize,
    corrections: usize,
    revision_zero: usize,
    revision_one: usize,
    ties: usize,
    sessions: BTreeSet<(String, String)>,
    workers: BTreeSet<(String, String, Option<String>)>,
    session_sources: BTreeMap<String, BTreeSet<String>>,
    long_event_id_bytes: usize,
    long_session_id_bytes: usize,
}

struct DigestRow<'a> {
    source_id: &'a str,
    event_id: &'a str,
    revision: u32,
    observed_at_unix_ns: u64,
    scope: &'a str,
    session_id: Option<&'a str>,
    worker_id: Option<&'a str>,
    turn_id: Option<&'a str>,
    operation_id: Option<&'a str>,
    fact: &'a Value,
}

impl DigestAccumulator {
    fn new() -> Self {
        Self {
            digest: Sha256::new(),
            canonical_source: None,
            previous_event_id: None,
            previous_revision: None,
            previous_time: None,
            observations: 0,
            distinct_events: 0,
            corrections: 0,
            revision_zero: 0,
            revision_one: 0,
            ties: 0,
            sessions: BTreeSet::new(),
            workers: BTreeSet::new(),
            session_sources: BTreeMap::new(),
            long_event_id_bytes: 0,
            long_session_id_bytes: 0,
        }
    }

    fn push(&mut self, row: DigestRow<'_>) -> Result<(), String> {
        let source_changed = self
            .canonical_source
            .as_ref()
            .is_none_or(|(source, _)| source != row.source_id);
        if source_changed {
            let encoded = canonical_json_string(&Value::String(row.source_id.to_owned()));
            self.canonical_source = Some((row.source_id.to_owned(), encoded));
            self.previous_event_id = None;
            self.previous_revision = None;
            self.previous_time = None;
        }
        if let Some(previous) = self.previous_event_id.as_deref() {
            match row.event_id.cmp(previous) {
                std::cmp::Ordering::Less => {
                    return Err(format!(
                        "usage rows out of A01 event order: {} after {}",
                        row.event_id, previous
                    ));
                }
                std::cmp::Ordering::Equal => {
                    if self.previous_revision != Some(0) || row.revision != 1 {
                        return Err(format!(
                            "usage revision order mismatch for {} revision {}",
                            row.event_id, row.revision
                        ));
                    }
                }
                std::cmp::Ordering::Greater => {
                    if row.revision != 0 {
                        return Err(format!(
                            "revision {} does not immediately follow its revision 0 for {}",
                            row.revision, row.event_id
                        ));
                    }
                }
            }
        } else if row.revision != 0 {
            return Err(format!(
                "first revision for {} is {}, not revision 0",
                row.event_id, row.revision
            ));
        }
        match row.revision {
            0 => {
                self.distinct_events += 1;
                self.revision_zero += 1;
            }
            1 => {
                self.corrections += 1;
                self.revision_one += 1;
            }
            other => return Err(format!("unsupported usage fixture revision {other}")),
        }
        if self.previous_time == Some(row.observed_at_unix_ns) {
            self.ties += 1;
        }
        let scope_matches = match row.scope {
            "source" => row.session_id.is_none(),
            "session" => row.session_id.is_some(),
            other => return Err(format!("invalid stored scope {other}")),
        };
        if !scope_matches {
            return Err(format!(
                "scope {} does not match session identity for {}",
                row.scope, row.event_id
            ));
        }
        if row.scope == "session" {
            let session_id = row.session_id.expect("session scope checked");
            self.sessions
                .insert((row.source_id.to_owned(), session_id.to_owned()));
            self.session_sources
                .entry(session_id.to_owned())
                .or_default()
                .insert(row.source_id.to_owned());
            if let Some(worker_id) = row.worker_id {
                self.workers.insert((
                    row.source_id.to_owned(),
                    session_id.to_owned(),
                    Some(worker_id.to_owned()),
                ));
            }
            if session_id.len() > 12 {
                self.long_session_id_bytes = self.long_session_id_bytes.max(session_id.len());
            }
        }
        if row.event_id.len() > 23 {
            self.long_event_id_bytes = self.long_event_id_bytes.max(row.event_id.len());
        }

        let source_json = &self
            .canonical_source
            .as_ref()
            .expect("source initialized")
            .1;
        let array = Value::Array(vec![
            Value::String(row.event_id.to_owned()),
            Value::from(row.revision),
            Value::from(row.observed_at_unix_ns),
            Value::String(row.scope.to_owned()),
            row.session_id
                .map(|value| Value::String(value.to_owned()))
                .unwrap_or(Value::Null),
            row.worker_id
                .map(|value| Value::String(value.to_owned()))
                .unwrap_or(Value::Null),
            row.turn_id
                .map(|value| Value::String(value.to_owned()))
                .unwrap_or(Value::Null),
            row.operation_id
                .map(|value| Value::String(value.to_owned()))
                .unwrap_or(Value::Null),
            row.fact.clone(),
            Value::Null,
        ]);
        let encoded = canonical_json_string(&array);
        self.digest.update(b"[");
        self.digest.update(source_json.as_bytes());
        self.digest.update(b",");
        self.digest.update(&encoded.as_bytes()[1..]);
        self.digest.update(b"\n");

        self.observations += 1;
        self.previous_event_id = Some(row.event_id.to_owned());
        self.previous_revision = Some(row.revision);
        self.previous_time = Some(row.observed_at_unix_ns);
        Ok(())
    }

    fn finish(self) -> (UsageProjectionStats, String) {
        let digest: [u8; 32] = self.digest.finalize().into();
        let logical_sha256 = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        let stats = UsageProjectionStats {
            observations: self.observations,
            distinct_events: self.distinct_events,
            corrections: self.corrections,
            revision_zero: self.revision_zero,
            revision_one: self.revision_one,
            sessions: self.sessions.len(),
            workers: self.workers.len(),
            ties: self.ties,
            shared_sessions: self
                .session_sources
                .values()
                .filter(|sources| sources.len() > 1)
                .count(),
            long_event_id_bytes: self.long_event_id_bytes,
            long_session_id_bytes: self.long_session_id_bytes,
        };
        (stats, logical_sha256)
    }
}

fn canonical_json_string(value: &Value) -> String {
    let mut output = String::new();
    write_canonical_json(value, &mut output);
    output
}

fn write_canonical_json(value: &Value, output: &mut String) {
    match value {
        Value::Null => output.push_str("null"),
        Value::Bool(flag) => output.push_str(if *flag { "true" } else { "false" }),
        Value::Number(number) => output.push_str(&number.to_string()),
        Value::String(text) => {
            output.push_str(&serde_json::to_string(text).expect("json string serializes"));
        }
        Value::Array(items) => {
            output.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    output.push(',');
                }
                write_canonical_json(item, output);
            }
            output.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            output.push('{');
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    output.push(',');
                }
                let encoded_key = serde_json::to_string(key).expect("json object key serializes");
                output.push_str(&encoded_key);
                output.push(':');
                write_canonical_json(&map[key], output);
            }
            output.push('}');
        }
    }
}

fn stream_usage_fixture_oracle(profile: UsageFixtureProfile) -> UsageFixtureOracle {
    let salt = profile.salt();
    let event_prefix = profile.event_prefix();
    let source_sessions = profile.per_source_sessions();
    let mut accumulator = DigestAccumulator::new();
    let mut sessions = Vec::with_capacity(profile.sessions);
    let mut total_reports = 0usize;
    let mut total_input_tokens = 0u128;
    let mut total_output_tokens = 0u128;
    for source_id in USAGE_FIXTURE_SOURCE_IDS {
        let mut reports_by_session = vec![0usize; source_sessions];
        let mut input_by_session = vec![0u128; source_sessions];
        let mut pending_revision_zero: Option<(String, usize, u64)> = None;
        for number in 0..profile.per_source_observations() {
            let observation = project_usage_observation(profile, salt, &event_prefix, number);
            let fact =
                serde_json::to_value(&observation.kind).expect("usage observation kind serializes");
            let identity_session_index = (number - observation.revision as usize) % source_sessions;
            let ObservationKind::Usage { input_tokens, .. } = &observation.kind else {
                unreachable!("usage fixture produces only usage observations");
            };
            let input_value = input_tokens.expect("usage fixture input tokens");
            accumulator
                .push(DigestRow {
                    source_id,
                    event_id: &observation.event_id,
                    revision: observation.revision,
                    observed_at_unix_ns: observation.observed_at_unix_ns,
                    scope: "session",
                    session_id: observation.identity.session_id.as_deref(),
                    worker_id: observation.identity.worker_id.as_deref(),
                    turn_id: observation.identity.turn_id.as_deref(),
                    operation_id: observation.identity.operation_id.as_deref(),
                    fact: &fact,
                })
                .expect("synthetic fixture rows are in A01 order");
            match observation.revision {
                0 => {
                    reports_by_session[identity_session_index] += 1;
                    input_by_session[identity_session_index] += input_value as u128;
                    pending_revision_zero = Some((
                        observation.event_id.clone(),
                        identity_session_index,
                        input_value,
                    ));
                }
                1 => {
                    let (previous_event, session_index, previous_value) = pending_revision_zero
                        .take()
                        .expect("correction follows revision 0");
                    assert_eq!(previous_event, observation.event_id);
                    assert_eq!(session_index, identity_session_index);
                    input_by_session[session_index] = input_by_session[session_index]
                        + input_value as u128
                        - previous_value as u128;
                }
                _ => unreachable!(),
            }
        }
        for (session_index, reports) in reports_by_session.into_iter().enumerate() {
            let input_tokens = input_by_session[session_index];
            sessions.push(UsageSessionOracle {
                source_id,
                session_id: profile.session_id(session_index),
                reports,
                input_tokens,
                output_tokens: reports as u128,
            });
            total_reports += reports;
            total_input_tokens += input_tokens;
            total_output_tokens += reports as u128;
        }
    }
    let (stats, logical_sha256) = accumulator.finish();
    UsageFixtureOracle {
        profile,
        stats,
        logical_sha256,
        sessions,
        total_reports,
        total_input_tokens,
        total_output_tokens,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum UsageFixtureStoreKind {
    LegacyV1,
    CandidateV5,
    CandidateD14,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct UsageFixtureStoreReceipt {
    pub(crate) logical_sha256: String,
    pub(crate) stats: UsageProjectionStats,
}

impl UsageFixtureStoreReceipt {
    pub(crate) fn matches(&self, oracle: &UsageFixtureOracle) -> bool {
        self.logical_sha256 == oracle.logical_sha256 && self.stats == oracle.stats
    }
}

pub(crate) fn store_projection_receipt(
    connection: &Connection,
    kind: UsageFixtureStoreKind,
) -> crate::Result<UsageFixtureStoreReceipt> {
    let sql = match kind {
        UsageFixtureStoreKind::LegacyV1 => {
            "SELECT source_id, event_id, revision, observed_at_unix_ns, scope,
                    session_id, worker_id, turn_id, operation_id, kind_json
             FROM agenturm_observations
             ORDER BY source_id, event_id, revision"
        }
        UsageFixtureStoreKind::CandidateV5 => {
            "SELECT CAST(s.source_id AS TEXT), o.event_id, o.revision,
                    o.observed_at_unix_ns, o.scope,
                    CAST(k.session_id AS TEXT), o.worker_id, o.turn_id,
                    o.operation_id, o.kind_json
             FROM agenturm_observations AS o
             JOIN agenturm_v2_source_keys AS s ON s.source_key = o.source_key
             LEFT JOIN agenturm_v2_session_keys AS k
               ON k.session_key = o.session_key AND k.source_key = o.source_key
             ORDER BY s.source_id, o.event_id, o.revision"
        }
        UsageFixtureStoreKind::CandidateD14 => {
            "SELECT s.source_id, h.event_id, h.revision,
                    h.observed_at_unix_ns, h.scope,
                    h.session_id, h.worker_id, h.turn_id,
                    h.operation_id, h.kind_json
             FROM d14_hot_rows AS h
             JOIN d10_sources AS s ON s.source_key = h.source_key
             ORDER BY s.source_id, h.event_id, h.revision"
        }
    };
    let mut statement = connection.prepare(sql)?;
    let mut rows = statement.query([])?;
    let mut accumulator = DigestAccumulator::new();
    while let Some(row) = rows.next()? {
        let source_id: String = row.get(0)?;
        let event_id: String = row.get(1)?;
        let revision: i64 = row.get(2)?;
        let observed_at_unix_ns: i64 = row.get(3)?;
        let scope: String = row.get(4)?;
        let session_id: Option<String> = row.get(5)?;
        let worker_id: Option<String> = row.get(6)?;
        let turn_id: Option<String> = row.get(7)?;
        let operation_id: Option<String> = row.get(8)?;
        let kind_json: String = row.get(9)?;
        let fact: Value = serde_json::from_str(&kind_json)
            .map_err(|_| crate::StoreError::Invalid("stored kind_json is invalid"))?;
        let revision = u32::try_from(revision)
            .map_err(|_| crate::StoreError::Invalid("stored revision is invalid"))?;
        let observed_at_unix_ns = u64::try_from(observed_at_unix_ns)
            .map_err(|_| crate::StoreError::Invalid("stored timestamp is invalid"))?;
        accumulator
            .push(DigestRow {
                source_id: &source_id,
                event_id: &event_id,
                revision,
                observed_at_unix_ns,
                scope: &scope,
                session_id: session_id.as_deref(),
                worker_id: worker_id.as_deref(),
                turn_id: turn_id.as_deref(),
                operation_id: operation_id.as_deref(),
                fact: &fact,
            })
            .map_err(|_| crate::StoreError::Invalid("invalid fixture store value"))?;
    }
    let (stats, logical_sha256) = accumulator.finish();
    Ok(UsageFixtureStoreReceipt {
        logical_sha256,
        stats,
    })
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct UsageFixtureAdmissionReceipt {
    pub(crate) store: &'static str,
    pub(crate) profile: &'static str,
    pub(crate) batches: usize,
    pub(crate) inserted_rows: usize,
    pub(crate) replayed_batches: usize,
    pub(crate) last_cursor: Option<String>,
}

pub(crate) fn admit_usage_fixture_v1(
    path: &Path,
    profile: UsageFixtureProfile,
    limits: UsageFixtureLimits,
    duplicate_first_batch: bool,
) -> crate::Result<UsageFixtureAdmissionReceipt> {
    let mut store = Store::open(path)?;
    let mut receipt = UsageFixtureAdmissionReceipt {
        store: "legacy-v1",
        profile: profile.name,
        ..UsageFixtureAdmissionReceipt::default()
    };
    let mut first_batch: Option<ObservationBatch> = None;
    let progress_started = std::time::Instant::now();
    let mut next_progress = if profile.observations >= 100_000 {
        100_000
    } else {
        usize::MAX
    };
    for fixture in profile.batches(limits) {
        let batch = if duplicate_first_batch && first_batch.is_none() {
            first_batch = Some(fixture.batch.clone());
            fixture.batch.clone()
        } else {
            fixture.batch
        };
        match store.commit_batch(&batch)? {
            crate::CommitOutcome::Committed { inserted } => {
                receipt.inserted_rows += inserted;
                receipt.batches += 1;
            }
            crate::CommitOutcome::Replay => {
                receipt.replayed_batches += 1;
            }
        }
        if receipt.inserted_rows >= next_progress {
            eprintln!(
                "v2_d12u_progress store=legacy-v1 profile={} inserted={} elapsed_ms={}",
                profile.name,
                receipt.inserted_rows,
                progress_started.elapsed().as_millis()
            );
            next_progress += 100_000;
        }
        receipt.last_cursor = Some(batch.next_cursor.clone());
    }
    if let Some(batch) = first_batch {
        match store.commit_batch(&batch)? {
            crate::CommitOutcome::Committed { .. } => {
                return Err(crate::StoreError::Invalid(
                    "duplicate usage fixture batch was inserted twice",
                ));
            }
            crate::CommitOutcome::Replay => {
                receipt.replayed_batches += 1;
            }
        }
    }
    Ok(receipt)
}

pub(crate) fn admit_usage_fixture_v5(
    path: &Path,
    profile: UsageFixtureProfile,
    limits: UsageFixtureLimits,
    duplicate_first_batch: bool,
) -> crate::Result<UsageFixtureAdmissionReceipt> {
    let mut store = CompactStore::create_fresh_v5(path)
        .map_err(|_| crate::StoreError::Invalid("cannot create compact v5 fixture store"))?;
    let mut receipt = UsageFixtureAdmissionReceipt {
        store: "candidate-v5",
        profile: profile.name,
        ..UsageFixtureAdmissionReceipt::default()
    };
    let mut first_batch: Option<ObservationBatch> = None;
    let progress_started = std::time::Instant::now();
    let mut next_progress = if profile.observations >= 100_000 {
        100_000
    } else {
        usize::MAX
    };
    for fixture in profile.batches(limits) {
        let batch = if duplicate_first_batch && first_batch.is_none() {
            first_batch = Some(fixture.batch.clone());
            fixture.batch.clone()
        } else {
            fixture.batch
        };
        admit_candidate_batch(&mut store, &batch, &mut receipt)?;
        if receipt.inserted_rows >= next_progress {
            eprintln!(
                "v2_d12u_progress store=candidate-v5 profile={} inserted={} elapsed_ms={}",
                profile.name,
                receipt.inserted_rows,
                progress_started.elapsed().as_millis()
            );
            next_progress += 100_000;
        }
        receipt.last_cursor = Some(batch.next_cursor.clone());
    }
    if let Some(batch) = first_batch {
        match store.admit_batch(&batch).map_err(map_candidate_error)? {
            crate::v2_receipts::AdmissionOutcome::Committed { .. } => {
                return Err(crate::StoreError::Invalid(
                    "duplicate usage fixture batch was inserted twice",
                ));
            }
            crate::v2_receipts::AdmissionOutcome::Replay { .. } => {
                receipt.replayed_batches += 1;
            }
        }
    }
    Ok(receipt)
}

fn admit_candidate_batch(
    store: &mut CompactStore,
    batch: &ObservationBatch,
    receipt: &mut UsageFixtureAdmissionReceipt,
) -> crate::Result<()> {
    match store.admit_batch(batch).map_err(map_candidate_error)? {
        crate::v2_receipts::AdmissionOutcome::Committed { inserted, .. } => {
            receipt.inserted_rows += inserted;
            receipt.batches += 1;
        }
        crate::v2_receipts::AdmissionOutcome::Replay { .. } => {
            receipt.replayed_batches += 1;
        }
    }
    Ok(())
}

fn map_candidate_error(_error: impl fmt::Debug) -> crate::StoreError {
    crate::StoreError::Invalid("compact v5 candidate operation failed")
}

pub(crate) fn verify_usage_scoped_page(
    oracle: &UsageFixtureOracle,
    source_id: &str,
    session_id: &str,
    page: &UsageHistoryPage,
) -> Result<(), String> {
    let expected = oracle
        .session(source_id, session_id)
        .ok_or_else(|| format!("oracle has no session {source_id}/{session_id}"))?;
    if page.scan_limited {
        return Err("scoped usage page is scan limited".into());
    }
    if page.days.iter().any(|day| day.retention_partial) {
        return Err("scoped usage page is retention partial".into());
    }
    if page.days.iter().any(|day| day.scan_partial) {
        return Err("scoped usage page is scan partial".into());
    }
    let reports: usize = page.days.iter().map(|day| day.native.reports).sum();
    let input_tokens = sum_optional_u128(&page.days, |totals| totals.input_tokens.as_deref())?;
    let output_tokens = sum_optional_u128(&page.days, |totals| totals.output_tokens.as_deref())?;
    if reports != expected.reports {
        return Err(format!(
            "scoped usage reports mismatch: got {reports}, expected {}",
            expected.reports
        ));
    }
    if input_tokens != expected.input_tokens {
        return Err(format!(
            "scoped usage input tokens mismatch: got {input_tokens}, expected {}",
            expected.input_tokens
        ));
    }
    if output_tokens != expected.output_tokens {
        return Err(format!(
            "scoped usage output tokens mismatch: got {output_tokens}, expected {}",
            expected.output_tokens
        ));
    }
    for day in &page.days {
        for absent in [
            day.native.cache_read_tokens.as_deref(),
            day.native.cache_write_tokens.as_deref(),
            day.native.reasoning_output_tokens.as_deref(),
            day.native.total_tokens.as_deref(),
        ] {
            if absent.is_some() {
                return Err("scoped usage reported unset token fields".into());
            }
        }
    }
    Ok(())
}

pub(crate) fn verify_usage_default_page(
    oracle: &UsageFixtureOracle,
    page: &UsageHistoryPage,
) -> Result<(), String> {
    let reports: usize = page.days.iter().map(|day| day.native.reports).sum();
    if oracle.default_query_is_complete() {
        if page.scan_limited {
            return Err("complete default usage page was marked scan limited".into());
        }
        if page
            .days
            .iter()
            .any(|day| day.retention_partial || day.scan_partial)
        {
            return Err("complete default usage page was marked partial".into());
        }
        if reports != oracle.total_reports {
            return Err(format!(
                "complete default reports mismatch: got {reports}, expected {}",
                oracle.total_reports
            ));
        }
    } else {
        if !page.scan_limited {
            return Err("truncated default usage page was not marked scan limited".into());
        }
        if reports != USAGE_DEFAULT_REPORT_LIMIT {
            return Err(format!(
                "truncated default reports mismatch: got {reports}, expected {}",
                USAGE_DEFAULT_REPORT_LIMIT
            ));
        }
        let day = page
            .days
            .get(oracle.profile.fixture_day_index())
            .ok_or_else(|| "fixture day is outside usage page".to_owned())?;
        if !day.scan_partial {
            return Err("truncated fixture day was not marked scan partial".into());
        }
        return Ok(());
    }
    let input_tokens = sum_optional_u128(&page.days, |totals| totals.input_tokens.as_deref())?;
    let output_tokens = sum_optional_u128(&page.days, |totals| totals.output_tokens.as_deref())?;
    if input_tokens != oracle.total_input_tokens || output_tokens != oracle.total_output_tokens {
        return Err(format!(
            "default token totals mismatch: got input={input_tokens}, output={output_tokens}, expected input={}, output={}",
            oracle.total_input_tokens, oracle.total_output_tokens
        ));
    }
    Ok(())
}

fn sum_optional_u128(
    days: &[crate::usage_history::UsageDay; 7],
    select: impl Fn(&crate::usage_history::UsageTotals) -> Option<&str>,
) -> Result<u128, String> {
    let mut total = 0u128;
    for day in days {
        if let Some(value) = select(&day.native) {
            total += value
                .parse::<u128>()
                .map_err(|_| format!("invalid token total {value}"))?;
        }
    }
    Ok(total)
}

pub(crate) fn query_usage_fixture_v1(
    store: &Store,
    profile: UsageFixtureProfile,
    source_id: Option<&str>,
    session_id: Option<&str>,
) -> crate::Result<UsageHistoryPage> {
    let query = UsageHistoryQuery {
        source_id: source_id
            .map(|value| ExtensionId::parse(value).expect("valid fixture source id")),
        session_id: session_id.map(ToOwned::to_owned),
        snapshot_id: None,
        end_unix_ns: profile.query_end_unix_ns(),
    };
    let sources: BTreeSet<ExtensionId> = USAGE_FIXTURE_SOURCE_IDS
        .iter()
        .map(|source| ExtensionId::parse(*source).expect("valid fixture source id"))
        .collect();
    store.query_usage_history(&query, Some(&sources))
}

pub(crate) fn query_usage_fixture_v5(
    store: &CompactStore,
    profile: UsageFixtureProfile,
    source_id: Option<&str>,
    session_id: Option<&str>,
) -> crate::Result<UsageHistoryPage> {
    let query = UsageHistoryQuery {
        source_id: source_id
            .map(|value| ExtensionId::parse(value).expect("valid fixture source id")),
        session_id: session_id.map(ToOwned::to_owned),
        snapshot_id: None,
        end_unix_ns: profile.query_end_unix_ns(),
    };
    let sources: BTreeSet<ExtensionId> = USAGE_FIXTURE_SOURCE_IDS
        .iter()
        .map(|source| ExtensionId::parse(*source).expect("valid fixture source id"))
        .collect();
    store.query_usage_history(&query, Some(&sources))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ArchiveFixtureMeasurement {
    pub(crate) profile: &'static str,
    pub(crate) fixture: &'static str,
    pub(crate) fixture_digest: &'static str,
    pub(crate) observations: usize,
    pub(crate) status: &'static str,
}

#[cfg(test)]
mod tests {
    use super::{
        USAGE_FIXTURE_PROFILES, USAGE_FIXTURE_SOURCE_IDS, UsageFixtureLimits, UsageFixtureProfile,
        UsageFixtureStoreKind, admit_usage_fixture_v1, admit_usage_fixture_v5,
        query_usage_fixture_v1, query_usage_fixture_v5, store_projection_receipt,
        verify_usage_default_page, verify_usage_scoped_page,
    };
    use crate::{CompactStore, ExtensionId, MetadataGrantKind, MetadataGrantScope};
    use std::path::PathBuf;

    struct FixtureTempDir {
        path: PathBuf,
    }

    impl Drop for FixtureTempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    use super::history_compactor;

    fn profile(name: &str) -> UsageFixtureProfile {
        USAGE_FIXTURE_PROFILES
            .iter()
            .copied()
            .find(|profile| profile.name == name)
            .expect("known usage fixture profile")
    }

    fn temp_store_path(label: &str) -> (FixtureTempDir, PathBuf) {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "agenturm-d12u-{label}-{}-{nonce}",
            std::process::id()
        ));
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&directory)
                .expect("create fixture temp directory");
        }
        #[cfg(not(unix))]
        std::fs::create_dir(&directory).expect("create fixture temp directory");
        let path = directory.join(format!("{label}.sqlite"));
        (FixtureTempDir { path: directory }, path)
    }

    fn assert_oracle_matches(profile: UsageFixtureProfile) {
        let oracle = profile.stream_oracle();
        println!(
            "v2_d12u identity profile={} observations={} distinct={} corrections={} sessions={} workers={} ties={} shared={} digest={}",
            profile.name,
            oracle.stats.observations,
            oracle.stats.distinct_events,
            oracle.stats.corrections,
            oracle.stats.sessions,
            oracle.stats.workers,
            oracle.stats.ties,
            oracle.stats.shared_sessions,
            oracle.logical_sha256
        );
        assert_eq!(oracle.logical_sha256, profile.expected_digest);
        assert_eq!(oracle.stats.observations, profile.observations);
        assert_eq!(
            oracle.stats.distinct_events,
            profile.expected_distinct_events
        );
        assert_eq!(oracle.stats.corrections, profile.expected_corrections);
        assert_eq!(oracle.stats.revision_zero, profile.expected_distinct_events);
        assert_eq!(oracle.stats.revision_one, profile.expected_corrections);
        assert_eq!(oracle.stats.sessions, profile.expected_sessions);
        assert_eq!(oracle.stats.workers, profile.expected_workers);
        assert_eq!(oracle.stats.ties, profile.expected_ties);
        assert_eq!(
            oracle.stats.shared_sessions,
            profile.expected_shared_sessions
        );
        assert_eq!(
            oracle.stats.long_event_id_bytes,
            profile.expected_long_event_id_bytes
        );
        assert_eq!(
            oracle.stats.long_session_id_bytes,
            profile.expected_long_session_id_bytes
        );
        assert_eq!(oracle.total_reports, profile.expected_distinct_events);
    }

    #[test]
    fn v2_d12u_identity() {
        for profile in USAGE_FIXTURE_PROFILES {
            assert_oracle_matches(profile);
        }
    }

    #[test]
    fn v2_d12u_stream() {
        let selected = profile("tiny");
        let limits = UsageFixtureLimits {
            batch_rows: 17,
            page_rows: 7,
        };
        let oracle = selected.stream_oracle();
        let mut batch_count = 0usize;
        let mut row_count = 0usize;
        let mut requests = std::collections::BTreeSet::new();
        let mut source_cursors: std::collections::BTreeMap<String, Option<String>> =
            std::collections::BTreeMap::new();
        for fixture in selected.batches(limits) {
            assert_eq!(fixture.receipt.profile, selected.name);
            assert!(fixture.receipt.row_count > 0);
            assert!(fixture.receipt.row_count <= limits.batch_rows);
            assert_eq!(fixture.receipt.row_count, fixture.batch.observations.len());
            assert_eq!(fixture.receipt.request_id, fixture.batch.request_id);
            assert!(requests.insert(fixture.batch.request_id.clone()));
            assert_eq!(
                fixture.batch.expected_cursor,
                source_cursors
                    .get(&fixture.batch.source_id)
                    .cloned()
                    .flatten()
            );
            source_cursors.insert(
                fixture.batch.source_id.clone(),
                Some(fixture.batch.next_cursor.clone()),
            );
            row_count += fixture.batch.observations.len();
            batch_count += 1;
        }
        assert_eq!(row_count, selected.observations);
        assert_eq!(row_count, 1_000);
        assert!(batch_count > limits.batch_rows);

        let (_v1_dir, v1_path) = temp_store_path("stream-v1");
        let v1_receipt =
            admit_usage_fixture_v1(&v1_path, selected, limits, true).expect("v1 admission");
        assert!(v1_receipt.inserted_rows > 0);
        assert_eq!(v1_receipt.inserted_rows, selected.observations);
        assert!(v1_receipt.replayed_batches >= 1);
        let v1 = crate::Store::open(&v1_path).expect("open v1 store");
        let v1_projection =
            store_projection_receipt(&v1.connection, UsageFixtureStoreKind::LegacyV1)
                .expect("v1 receipt");
        assert!(v1_projection.matches(&oracle));

        let (_v5_dir, v5_path) = temp_store_path("stream-v5");
        let v5_receipt =
            admit_usage_fixture_v5(&v5_path, selected, limits, true).expect("v5 admission");
        assert!(v5_receipt.inserted_rows > 0);
        assert_eq!(v5_receipt.inserted_rows, selected.observations);
        assert!(v5_receipt.replayed_batches >= 1);
        let v5 = CompactStore::open_existing_disk(&v5_path).expect("open v5 store");
        let v5_projection = store_projection_receipt(
            v5.diagnostic_connection(),
            UsageFixtureStoreKind::CandidateV5,
        )
        .expect("v5 receipt");
        assert!(v5_projection.matches(&oracle));

        let page = v1
            .query_observations(&crate::ObservationQuery::latest(limits.page_rows))
            .expect("bounded v1 observation page");
        assert!(page.observations.len() <= limits.page_rows);
        assert!(page.has_more);
        let v5_page = v5
            .query_observations(&crate::ObservationQuery::latest(limits.page_rows))
            .expect("bounded v5 observation page");
        assert!(v5_page.observations.len() <= limits.page_rows);
        assert!(v5_page.has_more);
        println!(
            "v2_d12u_stream batches={} batch_limit={} page_limit={} duplicate_replays={} v1_page={} v5_page={}",
            batch_count,
            limits.batch_rows,
            limits.page_rows,
            v5_receipt.replayed_batches,
            page.observations.len(),
            v5_page.observations.len()
        );
    }

    #[test]
    fn v2_d12u_coverage() {
        let tiny = profile("tiny");
        let tiny_oracle = tiny.stream_oracle();
        let (_v1_dir, v1_path) = temp_store_path("coverage-v1");
        let _ = admit_usage_fixture_v1(&v1_path, tiny, UsageFixtureLimits::default(), false)
            .expect("v1 tiny admission");
        let v1 = crate::Store::open(&v1_path).expect("open v1 store");
        let default_v1 = query_usage_fixture_v1(&v1, tiny, None, None).expect("v1 default");
        verify_usage_default_page(&tiny_oracle, &default_v1)
            .expect("tiny default usage is complete");
        let mut scoped_checked = 0usize;
        for oracle_session in &tiny_oracle.sessions {
            let page = query_usage_fixture_v1(
                &v1,
                tiny,
                Some(oracle_session.source_id),
                Some(&oracle_session.session_id),
            )
            .expect("v1 scoped usage");
            verify_usage_scoped_page(
                &tiny_oracle,
                oracle_session.source_id,
                &oracle_session.session_id,
                &page,
            )
            .expect("v1 scoped usage matches oracle");
            scoped_checked += 1;
        }
        assert_eq!(scoped_checked, 10);
        let corrected = tiny_oracle
            .session(USAGE_FIXTURE_SOURCE_IDS[0], &tiny.session_id(0))
            .expect("corrected session present");
        let uncorrected = tiny_oracle
            .session(USAGE_FIXTURE_SOURCE_IDS[0], &tiny.session_id(1))
            .expect("uncorrected session present");
        assert_eq!(corrected.reports, 100);
        assert_eq!(uncorrected.reports, 99);
        let salt = tiny.salt();
        let revision_zero_sum: u128 = (0..tiny.per_source_observations())
            .filter(|number| number % 257 != 256)
            .filter(|number| number % tiny.per_source_sessions() == 0)
            .map(|number| ((salt + number as u64) % 4093) as u128)
            .sum();
        let expected_corrected =
            revision_zero_sum - ((salt + 255) % 4093) as u128 + ((salt + 256) % 4093) as u128;
        assert_eq!(corrected.input_tokens, expected_corrected);
        assert_ne!(corrected.input_tokens, revision_zero_sum);

        let standard = profile("standard");
        let standard_oracle = standard.stream_oracle();
        let (_v5_std_dir, v5_std_path) = temp_store_path("coverage-v5-standard");
        let standard_limits = UsageFixtureLimits {
            batch_rows: 512,
            page_rows: 64,
        };
        let standard_receipt =
            admit_usage_fixture_v5(&v5_std_path, standard, standard_limits, false)
                .expect("v5 standard admission");
        assert_eq!(standard_receipt.inserted_rows, standard.observations);
        let v5_standard = CompactStore::open_existing_disk(&v5_std_path).expect("open v5");
        let default_standard =
            query_usage_fixture_v5(&v5_standard, standard, None, None).expect("v5 default");
        verify_usage_default_page(&standard_oracle, &default_standard)
            .expect("standard default partial usage carries complete contract");
        assert!(default_standard.scan_limited);
        assert!(
            verify_usage_scoped_page(
                &standard_oracle,
                USAGE_FIXTURE_SOURCE_IDS[0],
                &standard.session_id(0),
                &default_standard
            )
            .is_err()
        );

        let scoped_standard = query_usage_fixture_v5(
            &v5_standard,
            standard,
            Some(USAGE_FIXTURE_SOURCE_IDS[0]),
            Some(&standard.session_id(0)),
        )
        .expect("v5 scoped standard usage");
        verify_usage_scoped_page(
            &standard_oracle,
            USAGE_FIXTURE_SOURCE_IDS[0],
            &standard.session_id(0),
            &scoped_standard,
        )
        .expect("scoped standard usage is complete and corrected");
        let mut truncated_default = default_standard.clone();
        truncated_default.days[standard.fixture_day_index()].scan_partial = false;
        assert!(verify_usage_default_page(&standard_oracle, &truncated_default).is_err());
        let mut truncated_scoped = scoped_standard.clone();
        truncated_scoped.scan_limited = true;
        assert!(
            verify_usage_scoped_page(
                &standard_oracle,
                USAGE_FIXTURE_SOURCE_IDS[0],
                &standard.session_id(0),
                &truncated_scoped
            )
            .is_err()
        );
        assert_eq!(
            standard_oracle
                .sessions
                .iter()
                .filter(|row| row.reports > 0)
                .count(),
            standard.sessions
        );
        println!(
            "v2_d12u_coverage scoped_checked={} partial_default_reports={} partial_default_scan_limited={} v1_default_reports={}",
            scoped_checked,
            default_standard
                .days
                .iter()
                .map(|day| day.native.reports)
                .sum::<usize>(),
            default_standard.scan_limited,
            default_v1
                .days
                .iter()
                .map(|day| day.native.reports)
                .sum::<usize>()
        );
    }

    #[test]
    fn v2_d12u_grants() {
        // Internal test-only bridge: reads the stored grant nonce directly and
        // reconstructs the dormant history_compactor::HistoryCompactionGrant
        // to verify revocation denial at that dormant primitive. This does NOT
        // exercise or satisfy the blocked D08 public grant-authority gate
        // (v2_d08_grant_authority), which requires a separate activation bridge.
        let selected = profile("tiny");
        let limits = UsageFixtureLimits {
            batch_rows: 100,
            page_rows: 32,
        };
        let (_dir, path) = temp_store_path("grants-v5");
        let mut store = CompactStore::create_fresh_v5(&path).expect("create v5");
        let source_id = ExtensionId::parse(USAGE_FIXTURE_SOURCE_IDS[0]).expect("source id");
        let fingerprint = [0x3cu8; 32];
        let scope =
            MetadataGrantScope::new(source_id.clone(), MetadataGrantKind::Usage, fingerprint);
        let grant = store
            .grant_evidence_metadata(&scope)
            .expect("grant metadata");
        assert_eq!(grant.scope(), &scope);
        assert!(grant.epoch() > 0);
        let mut batches = selected.batches(limits);
        let first = batches.next().expect("first batch");
        store.admit_batch(&first.batch).expect("admit first batch");
        let stored: (i64, [u8; 16]) = store
            .diagnostic_connection()
            .query_row(
                "SELECT epoch, nonce FROM agenturm_content_grants
                 WHERE source_id=?1 AND kind=?2 AND enabled=1",
                rusqlite::params![source_id.as_str(), "usage"],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("stored grant");
        assert_eq!(stored.0, grant.epoch());
        let mut nonce = [0u8; 16];
        nonce.copy_from_slice(&stored.1);
        let compact_grant = history_compactor::HistoryCompactionGrant {
            source_id: source_id.as_str().to_owned(),
            session_id: Some(selected.session_id(0)),
            target: history_compactor::ArchiveGrantTarget::Usage,
            source_fingerprint: fingerprint,
            epoch: grant.epoch(),
            nonce,
        };
        drop(batches);
        drop(first);
        // Keep the candidate snapshot/incarnation installed through the normal
        // retention helper before the raw compaction connection opens.
        crate::retention::renew_read_incarnation(store.diagnostic_connection())
            .expect("renew read incarnation");
        drop(store);

        let mut connection = rusqlite::Connection::open(&path).expect("raw open v5");
        let snapshot = rusqlite::Connection::open(&path)
            .expect("snapshot connection")
            .query_row(
                "SELECT (SELECT value FROM agenturm_store_meta WHERE key='read_incarnation'),
                        (SELECT COALESCE(MAX(sequence), 0) FROM agenturm_history_batches)",
                [],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            )
            .expect("read snapshot state");
        let explicit_snapshot = history_compactor::CompactionSnapshot {
            snapshot_id: snapshot.1 as u64,
            incarnation: snapshot.0,
        };
        let outcome = history_compactor::compact_one_batch(
            &mut connection,
            &compact_grant,
            i64::MAX as u64,
            Some(&explicit_snapshot),
            &[],
        )
        .expect("grant authorizes one bounded compaction batch");
        assert!(outcome.selected_records > 0);
        assert_eq!(outcome.archived_records, outcome.selected_records);
        assert!(outcome.committed);
        drop(connection);

        let mut store = CompactStore::open_existing_disk(&path).expect("reopen v5");
        let revoked = store
            .revoke_evidence_metadata(&scope)
            .expect("revoke metadata grant");
        assert!(revoked);
        drop(store);
        let mut connection = rusqlite::Connection::open(&path).expect("raw reopen v5");
        let denied = history_compactor::compact_one_batch(
            &mut connection,
            &compact_grant,
            i64::MAX as u64,
            None,
            &[],
        );
        match denied {
            Err(history_compactor::HistoryCompactionError::GrantChanged) => {}
            other => panic!("revoked grant did not deny subsequent archive batch: {other:?}"),
        }
        println!(
            "v2_d12u_grants path=internal-test-only-HistoryCompactionGrant-bridge (dormant primitive revocation check; NOT D08 public grant-authority gate) first_selection={} first_archived={} first_committed={} revoked={} denied=GrantChanged",
            outcome.selected_records, outcome.archived_records, outcome.committed, revoked
        );
    }

    fn full_fixture_check(profile: UsageFixtureProfile) -> crate::Result<()> {
        let profile_started = std::time::Instant::now();
        let oracle = profile.stream_oracle();
        let oracle_ms = profile_started.elapsed().as_millis();
        assert_eq!(oracle.logical_sha256, profile.expected_digest);
        let limits = UsageFixtureLimits {
            batch_rows: 2_048,
            page_rows: 256,
        };
        let started = std::time::Instant::now();
        let (_v1_dir, v1_path) = temp_store_path(&format!("full-{}-v1", profile.name));
        let v1_receipt = admit_usage_fixture_v1(&v1_path, profile, limits, false)?;
        assert_eq!(v1_receipt.inserted_rows, profile.observations);
        let v1 = crate::Store::open(&v1_path)?;
        let v1_projection =
            store_projection_receipt(&v1.connection, UsageFixtureStoreKind::LegacyV1)?;
        assert!(v1_projection.matches(&oracle));
        let v1_default = query_usage_fixture_v1(&v1, profile, None, None)?;
        verify_usage_default_page(&oracle, &v1_default)
            .map_err(|_| crate::StoreError::Invalid("v1 usage coverage mismatch"))?;
        drop(v1);
        drop(_v1_dir);
        let v1_ms = started.elapsed().as_millis();
        eprintln!("v2_d12u_full profile={} v1_ms={}", profile.name, v1_ms);

        let expected_batches = USAGE_FIXTURE_SOURCE_IDS.len()
            * profile
                .per_source_observations()
                .div_ceil(limits.batch_rows);
        let v5_started = std::time::Instant::now();
        let (_v5_dir, v5_path) = temp_store_path(&format!("full-{}-v5", profile.name));
        let v5_receipt = admit_usage_fixture_v5(&v5_path, profile, limits, false)?;
        let v5_admit_ms = v5_started.elapsed().as_millis();
        eprintln!(
            "v2_d12u_full profile={} v5_admit_ms={}",
            profile.name, v5_admit_ms
        );
        assert_eq!(v1_receipt.batches, expected_batches);
        assert_eq!(v5_receipt.batches, expected_batches);
        assert_eq!(v1_receipt.batches, v5_receipt.batches);
        assert_eq!(v5_receipt.inserted_rows, profile.observations);
        let v5 = CompactStore::open_existing_disk(&v5_path)
            .map_err(|_| crate::StoreError::Invalid("cannot reopen full v5 fixture"))?;
        let v5_projection = store_projection_receipt(
            v5.diagnostic_connection(),
            UsageFixtureStoreKind::CandidateV5,
        )?;
        assert!(v5_projection.matches(&oracle));
        let v5_default = query_usage_fixture_v5(&v5, profile, None, None)?;
        verify_usage_default_page(&oracle, &v5_default)
            .map_err(|_| crate::StoreError::Invalid("v5 usage coverage mismatch"))?;
        let v5_ms = v5_started.elapsed().as_millis();
        let total_ms = profile_started.elapsed().as_millis();
        let measurement = profile.archive_measurement();
        println!(
            "v2_d12u_full profile={} fixture={} digest={} observations={} batches={} v1_inserted={} v5_inserted={} default_reports={} scan_limited={} archive_status={} oracle_ms={} v1_ms={} v5_admit_ms={} v5_ms={} total_ms={}",
            profile.name,
            measurement.fixture,
            oracle.logical_sha256,
            profile.observations,
            v1_receipt.batches,
            v1_receipt.inserted_rows,
            v5_receipt.inserted_rows,
            v5_default
                .days
                .iter()
                .map(|day| day.native.reports)
                .sum::<usize>(),
            v5_default.scan_limited,
            measurement.status,
            oracle_ms,
            v1_ms,
            v5_admit_ms,
            v5_ms,
            total_ms
        );
        Ok(())
    }

    #[test]
    #[ignore]
    fn v2_d12u_full() {
        for profile in USAGE_FIXTURE_PROFILES {
            full_fixture_check(profile).expect("full usage fixture qualification check");
        }
    }
}
