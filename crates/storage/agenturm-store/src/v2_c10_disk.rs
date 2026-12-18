//! Explicit disk-backed C10 qualification runner.
//!
//! This ignored test drives the checked-in A01 `source.py` framed producer,
//! admits each exact batch into a writable V1 store and the compact candidate,
//! verifies the supported C07/C08/C09 read surfaces, then seals raw SQLite
//! database/WAL/SHM copies and live row inventories for profiling. It is not a
//! production dispatch path, and it does not claim coverage for A01 workloads
//! that the compact candidate does not yet support.

use super::SyntheticCandidateFixture;
use crate::v2_receipts::AdmissionOutcome;
use crate::{
    CommitOutcome, ObservationBatch, ObservationIdentity, ObservationKind, SessionQuery, Store,
    StoredObservation, StoredScope,
};
use agenturm_kernel::retained_history::UsageHistoryQuery;
use agenturm_kernel::{MAX_DURABLE_SNAPSHOT_OBSERVATIONS, ObservationQuery};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

const A01_SEED: u32 = 35_035;
const A01_SOURCE_IDS: [&str; 2] = ["fixture.storage-a", "fixture.storage-b"];
const A01_FRAME_BYTES: usize = 64 * 1024;
const A01_POLL_RECORDS: usize = 256;
const USAGE_DAY_NS: u64 = 86_400_000_000_000;

#[derive(Clone, Copy)]
struct Profile {
    name: &'static str,
    mode: &'static str,
    sessions: usize,
    observations: usize,
}

impl Profile {
    const fn per_source(self) -> usize {
        self.observations / A01_SOURCE_IDS.len()
    }

    fn source_sessions(self) -> usize {
        self.sessions / A01_SOURCE_IDS.len()
    }

    fn batch_count(self) -> usize {
        let per_source = self.per_source();
        let batches_per_source = per_source.div_ceil(A01_POLL_RECORDS);
        batches_per_source * A01_SOURCE_IDS.len()
    }
}

// These are the A01 smoke workload contracts. The runner always qualifies the
// smallest profile first and only proceeds after its exact read parity passes.
const PROFILES: [Profile; 3] = [
    Profile {
        name: "tiny-smoke",
        mode: "usage",
        sessions: 4,
        observations: 20,
    },
    Profile {
        name: "standard-smoke",
        mode: "usage",
        sessions: 4,
        observations: 520,
    },
    Profile {
        name: "tool-heavy-smoke",
        mode: "tool-heavy",
        sessions: 4,
        observations: 532,
    },
];

#[test]
#[ignore = "disk qualification writes retained synthetic DB/WAL/SHM evidence; set AGENTURM_C10_OUTPUT_DIR"]
fn c10_disk_qualification_runner() {
    let output_root = reserve_output_root();
    let work_root = output_root.join(".working");
    create_private_dir(&work_root);
    let mut profile_reports = Vec::new();

    for profile in PROFILES {
        let evidence = qualify_profile(&output_root, &work_root, profile);
        profile_reports.push(evidence);
        write_report(&output_root, &profile_reports);
    }

    let report = json!({
        "schema": "agenturm-storage-v2-c10-disk-qualification/1",
        "qualification": "synthetic-only; no production dispatch, migration, or retention change",
        "seed": A01_SEED,
        "profiles": profile_reports,
        "unsupported": [
            "A01 full standard, large, tool-heavy, telemetry-heavy, payload-heavy, and long-id workloads",
            "OTLP ingestion, telemetry payloads, linked traces, host inventory, retention pruning, and migration",
            "production runtime collection/decoder path; batches come from the checked-in A01 source.py framed producer and are admitted directly to both stores"
        ],
    });
    write_json_atomic(&output_root.join("report.json"), &report);
    fs::remove_dir_all(&work_root)
        .expect("remove task-owned working databases after sealing snapshots");
    println!(
        "C10 disk qualification evidence: {}",
        output_root.join("report.json").display()
    );
}

fn reserve_output_root() -> PathBuf {
    let configured = std::env::var_os("AGENTURM_C10_OUTPUT_DIR")
        .expect("set AGENTURM_C10_OUTPUT_DIR to a new, empty destination outside HOME");
    let requested = PathBuf::from(configured);
    assert!(
        requested.is_absolute(),
        "qualification destination must be absolute"
    );
    assert!(
        !requested
            .components()
            .any(|component| component == Component::ParentDir),
        "qualification destination must not contain '..'"
    );
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .and_then(|path| fs::canonicalize(path).ok());
    #[cfg(unix)]
    let (operator_uid, operator_gid) = home
        .as_ref()
        .and_then(|path| fs::metadata(path).ok())
        .map(|metadata| {
            use std::os::unix::fs::MetadataExt;
            (metadata.uid(), metadata.gid())
        })
        .expect("read operator HOME ownership for destination safety");
    #[cfg(unix)]
    validate_destination_ancestors(&requested, operator_uid, operator_gid);
    #[cfg(not(unix))]
    validate_destination_ancestors(&requested);
    if let Some(home) = home {
        assert!(
            !requested.starts_with(home),
            "qualification destination must be outside operator HOME"
        );
    }
    assert!(
        fs::symlink_metadata(&requested).is_err(),
        "refusing existing qualification destination {}",
        requested.display()
    );

    create_private_dir(&requested);
    requested
}

#[cfg(unix)]
fn validate_destination_ancestors(requested: &Path, operator_uid: u32, operator_gid: u32) {
    let mut current = PathBuf::new();
    let components: Vec<_> = requested.components().collect();
    for (index, component) in components.iter().enumerate() {
        current.push(component.as_os_str());
        if index + 1 == components.len() {
            break;
        }
        let metadata = fs::symlink_metadata(&current).unwrap_or_else(|error| {
            panic!(
                "invalid destination ancestor {}: {error}",
                current.display()
            )
        });
        assert!(
            !metadata.file_type().is_symlink() && metadata.is_dir(),
            "qualification path ancestors must be real directories: {}",
            current.display()
        );
        use std::os::unix::fs::MetadataExt;
        let mode = metadata.mode();
        let trusted_operator_group =
            mode & 0o002 == 0 && mode & 0o020 != 0 && metadata.gid() == operator_gid;
        assert!(
            mode & 0o022 == 0
                || mode & 0o1000 != 0
                || (metadata.uid() == operator_uid && trusted_operator_group),
            "refusing group/world-writable non-sticky ancestor {}",
            current.display()
        );
    }
}

#[cfg(not(unix))]
fn validate_destination_ancestors(requested: &Path) {
    let mut current = PathBuf::new();
    let components: Vec<_> = requested.components().collect();
    for (index, component) in components.iter().enumerate() {
        current.push(component.as_os_str());
        if index + 1 == components.len() {
            break;
        }
        let metadata = fs::symlink_metadata(&current).unwrap_or_else(|error| {
            panic!(
                "invalid destination ancestor {}: {error}",
                current.display()
            )
        });
        assert!(
            !metadata.file_type().is_symlink() && metadata.is_dir(),
            "qualification path ancestors must be real directories: {}",
            current.display()
        );
    }
}

fn create_private_dir(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        builder
            .create(path)
            .unwrap_or_else(|error| panic!("create new directory {}: {error}", path.display()));
    }
    #[cfg(not(unix))]
    fs::create_dir(path)
        .unwrap_or_else(|error| panic!("create new directory {}: {error}", path.display()));
}

fn qualify_profile(output_root: &Path, work_root: &Path, profile: Profile) -> Value {
    let work = work_root.join(profile.name);
    let v1_work = work.join("v1");
    let compact_work = work.join("compact");
    create_private_dir(&work);
    create_private_dir(&v1_work);
    create_private_dir(&compact_work);
    let v1_path = v1_work.join("history.sqlite");
    let compact_path = compact_work.join("history.sqlite");

    let mut v1 = Store::open(&v1_path).expect("open new writable V1 fixture");
    v1.connection
        .pragma_update(None, "wal_autocheckpoint", 0)
        .expect("disable V1 automatic WAL checkpoint");
    let checkpoint: i64 = v1
        .connection
        .pragma_query_value(None, "wal_autocheckpoint", |row| row.get(0))
        .expect("read V1 automatic checkpoint setting");
    assert_eq!(checkpoint, 0);

    let mut compact = SyntheticCandidateFixture::create_new_disk(&compact_path)
        .expect("create disk compact candidate");
    let mut batches = 0usize;
    let mut admitted_observations = 0usize;
    let mut maximum_time = 0u64;
    let mut admitted_by_source = BTreeMap::<String, Vec<StoredObservation>>::new();
    for source_id in A01_SOURCE_IDS {
        let source_root = work.join(source_id);
        let source_batches = run_a01_source(profile, source_id, &source_root);
        for batch in source_batches {
            assert_eq!(batch.source_id, source_id);
            assert!(
                batch
                    .observations
                    .iter()
                    .all(|observation| observation.identity.scope == StoredScope::Session)
            );
            maximum_time = maximum_time.max(
                batch
                    .observations
                    .iter()
                    .map(|observation| observation.observed_at_unix_ns)
                    .max()
                    .unwrap_or(0),
            );
            admitted_by_source
                .entry(source_id.to_owned())
                .or_default()
                .extend(batch.observations.iter().cloned());

            let v1_outcome = v1.commit_batch(&batch).expect("admit A01 batch to V1");
            let compact_outcome = compact
                .admit_batch(&batch)
                .expect("admit identical A01 batch to compact");
            let inserted = match v1_outcome {
                CommitOutcome::Committed { inserted } => inserted,
                CommitOutcome::Replay => panic!("fresh V1 run unexpectedly replayed a batch"),
            };
            assert!(
                matches!(compact_outcome, AdmissionOutcome::Committed { .. }),
                "fresh compact run unexpectedly replayed a batch"
            );
            assert_eq!(compact_outcome.inserted(), inserted);
            assert_eq!(inserted, batch.observations.len());
            admitted_observations += inserted;
            batches += 1;
        }
    }
    assert_eq!(batches, profile.batch_count());
    assert_eq!(admitted_observations, profile.observations);

    let expected_projection = A01_SOURCE_IDS
        .iter()
        .map(|source_id| {
            let actual = actual_projection_digest(
                source_id,
                admitted_by_source
                    .get(*source_id)
                    .expect("A01 source observations were admitted"),
            );
            let expected = expected_projection_contract(profile, source_id);
            assert_eq!(
                actual["logical_sha256"], expected["logical_sha256"],
                "A01 expected.py projection parity for {source_id}"
            );
            assert_eq!(
                actual["rows"], expected["rows"],
                "A01 expected.py row count for {source_id}"
            );
            assert_eq!(
                actual["by_kind"], expected["by_kind"],
                "A01 expected.py kind counts for {source_id}"
            );
            json!({
                "source_id": source_id,
                "actual": actual,
                "expected": expected,
            })
        })
        .collect::<Vec<_>>();

    let observation_query = ObservationQuery::latest(MAX_DURABLE_SNAPSHOT_OBSERVATIONS);
    let v1_history = v1
        .query_observations(&observation_query)
        .expect("read V1 observation history");
    let compact_history = compact
        .query_observations(&observation_query)
        .expect("read compact observation history");
    assert_eq!(
        compact_history, v1_history,
        "C07 observation history parity"
    );
    assert!(!v1_history.has_more);
    assert_eq!(v1_history.observations.len(), profile.observations);

    let session_query = SessionQuery::latest(256);
    let v1_sessions = v1.query_sessions(&session_query).expect("read V1 roster");
    let compact_sessions = compact
        .query_sessions(&session_query)
        .expect("read compact roster");
    assert_eq!(compact_sessions, v1_sessions, "C08 session roster parity");
    assert_eq!(v1_sessions.sessions.len(), profile.sessions);

    let end_unix_ns = maximum_time
        .checked_add(USAGE_DAY_NS)
        .expect("A01 usage query end timestamp");
    let usage_query = UsageHistoryQuery {
        source_id: None,
        session_id: None,
        snapshot_id: None,
        end_unix_ns,
    };
    let v1_usage = v1
        .query_usage_history(&usage_query, None)
        .expect("read V1 usage projection");
    let compact_usage = compact
        .query_usage_history(&usage_query, None)
        .expect("read compact usage projection");
    assert_eq!(compact_usage, v1_usage, "C09 usage projection parity");

    let history_sha256 = value_sha256(&v1_history);
    let roster_sha256 = value_sha256(&v1_sessions);
    let usage_sha256 = value_sha256(&v1_usage);
    let v1_inventory = database_inventory(&v1.connection);
    let compact_inventory = database_inventory(&compact.connection);
    assert_eq!(
        v1_inventory["retention_state"], compact_inventory["retention_state"],
        "V1 and compact retention state must remain neutral and equivalent"
    );
    assert_eq!(v1_inventory["retention_state"], json!([[1, 0, 0, 0]]));
    assert_eq!(v1_inventory["journal_mode"], "wal");
    assert_eq!(compact_inventory["journal_mode"], "wal");
    assert_eq!(v1_inventory["synchronous"], 2, "V1 uses FULL sync");
    assert_eq!(
        compact_inventory["synchronous"], 2,
        "compact uses FULL sync"
    );
    assert_eq!(v1_inventory["wal_autocheckpoint"], 0);
    assert_eq!(compact_inventory["wal_autocheckpoint"], 0);

    let v1_snapshot = output_root.join(profile.name).join("v1");
    let compact_snapshot = output_root.join(profile.name).join("compact");
    create_private_dir(&output_root.join(profile.name));
    create_private_dir(&v1_snapshot);
    create_private_dir(&compact_snapshot);
    seal_sqlite_files(&v1_path, &v1_snapshot);
    seal_sqlite_files(&compact_path, &compact_snapshot);

    // Close the live stores before checking that each sealed DB/WAL/SHM set can
    // independently answer a real query. These are byte copies of the live
    // files, not SQLite backups or compact-to-V1 fallbacks.
    drop(compact);
    drop(v1);
    let v1_sealed_rows = verify_sealed_snapshot(&v1_snapshot.join("history.sqlite"));
    let compact_sealed_rows = verify_sealed_snapshot(&compact_snapshot.join("history.sqlite"));
    assert_eq!(v1_sealed_rows["observations"], profile.observations);
    assert_eq!(compact_sealed_rows["observations"], profile.observations);

    let unsupported = if profile.mode == "tool-heavy" {
        vec!["native usage facts are absent from this workload"]
    } else {
        vec!["tool lifecycle facts are absent from this workload"]
    };
    json!({
        "profile": profile.name,
        "producer": {
            "contract": "scripts/storage_v2/source.py",
            "expected_projection_contract": "scripts/storage_v2/expected.py:adapter_facts",
            "mode": profile.mode,
            "seed": A01_SEED,
            "source_ids": A01_SOURCE_IDS,
            "producer_records": profile.observations,
            "records_per_source": profile.per_source(),
            "sessions": profile.sessions,
            "batches": batches,
            "batch_size_limit": A01_POLL_RECORDS,
        },
        "admission": {
            "matched_batch_digest_inputs": true,
            "v1_and_compact_inserted_rows": admitted_observations,
            "retention_actions": 0,
            "retention_state_equivalent": true,
        },
        "read_equivalence": {
            "c07_observation_history": true,
            "c08_session_roster": true,
            "c09_usage_projection": true,
            "history_rows": v1_history.observations.len(),
            "history_has_more": v1_history.has_more,
            "sessions": v1_sessions.sessions.len(),
            "usage_reports": v1_usage.days.iter().map(|day| day.native.reports).sum::<usize>(),
            "history_sha256": history_sha256,
            "roster_sha256": roster_sha256,
            "usage_sha256": usage_sha256,
        },
        "expected_projection": expected_projection,
        "v1_inventory": v1_inventory,
        "compact_inventory": compact_inventory,
        "sealed_v1": snapshot_file_inventory(&v1_snapshot),
        "sealed_compact": snapshot_file_inventory(&compact_snapshot),
        "sealed_query_row_counts": {
            "v1": v1_sealed_rows,
            "compact": compact_sealed_rows,
        },
        "workload_not_exercised": unsupported,
    })
}

fn run_a01_source(profile: Profile, source_id: &str, source_root: &Path) -> Vec<ObservationBatch> {
    create_private_dir(source_root);
    let config = json!({
        "mode": profile.mode,
        "seed": A01_SEED,
        "sessions": profile.source_sessions(),
        "records": profile.per_source(),
    });
    fs::write(
        source_root.join("source.json"),
        serde_json::to_vec(&config).expect("encode A01 source config"),
    )
    .expect("write A01 source config");

    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../scripts/storage_v2/source.py")
        .canonicalize()
        .expect("locate checked-in A01 source producer");
    let python = std::env::var_os("AGENTURM_PYTHON").unwrap_or_else(|| "python3".into());
    let mut child = Command::new(python)
        .arg("-I")
        .arg("-B")
        .arg(script)
        .env("AGENTURM_PLUGIN_SOURCE_ROOT", source_root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("start checked-in A01 source producer");
    let mut producer = ProducerProcess::new(&mut child);
    producer.send(&json!({"type": "hello", "protocol": 1}));
    let hello = producer.receive();
    assert_eq!(hello["type"], "hello_ack");
    assert_eq!(hello["protocol"], 1);
    assert_eq!(hello["plugin_id"], "fixture.storage-v2");
    assert_eq!(
        hello["features"],
        json!(["source-adapter/1", "configured-root/1"])
    );

    let mut cursor = String::new();
    let mut batches = Vec::new();
    let mut observed = 0usize;
    while observed < profile.per_source() {
        producer.send(&json!({
            "type": "poll",
            "protocol": 1,
            "source_id": source_id,
            "cursor": cursor,
            "max_records": A01_POLL_RECORDS,
            "max_bytes": A01_FRAME_BYTES,
        }));
        let reply = producer.receive();
        assert_eq!(reply["type"], "batch");
        assert_eq!(reply["protocol"], 1);
        assert_eq!(reply["source_id"], source_id);
        let records = reply["records"]
            .as_array()
            .expect("A01 producer records array");
        assert!(
            !records.is_empty(),
            "A01 producer returned an empty partial batch"
        );
        assert!(records.len() <= A01_POLL_RECORDS);
        let next_cursor = required_str(&reply, "cursor").to_owned();
        let start = cursor.parse::<usize>().unwrap_or(0);
        let next = next_cursor.parse::<usize>().expect("decimal A01 cursor");
        assert_eq!(
            next - start,
            records.len(),
            "A01 cursor advances by records"
        );
        assert!(next <= profile.per_source());
        let observations = records.iter().map(decode_a01_record).collect::<Vec<_>>();
        let batch = ObservationBatch::new_deterministic(
            source_id,
            (!cursor.is_empty()).then(|| cursor.clone()),
            next_cursor.clone(),
            observations,
        )
        .expect("build validated deterministic A01 admission batch");
        observed += records.len();
        cursor = next_cursor;
        producer.send(&json!({
            "type": "ack",
            "protocol": 1,
            "source_id": source_id,
            "cursor": cursor,
        }));
        batches.push(batch);
    }
    producer.send(&json!({"type": "stop", "protocol": 1}));
    producer.finish();
    assert_eq!(observed, profile.per_source());
    batches
}

fn decode_a01_record(record: &Value) -> StoredObservation {
    let identity = &record["identity"];
    let payload = &record["payload"];
    let kind = match required_str(record, "kind") {
        "usage" => ObservationKind::Usage {
            input_tokens: payload.get("input_tokens").and_then(Value::as_u64),
            output_tokens: payload.get("output_tokens").and_then(Value::as_u64),
            cache_read_tokens: payload.get("cache_read_tokens").and_then(Value::as_u64),
            cache_write_tokens: payload.get("cache_write_tokens").and_then(Value::as_u64),
            total_tokens: payload.get("total_tokens").and_then(Value::as_u64),
        },
        "tool" => ObservationKind::Tool {
            category: required_str(payload, "category").to_owned(),
            result: required_str(payload, "result").to_owned(),
        },
        kind => panic!("unsupported kind from scoped A01 profile: {kind}"),
    };
    let observed_at_unix_ns = required_str(record, "time_ns")
        .parse()
        .expect("A01 timestamp is canonical decimal u64");
    StoredObservation {
        event_id: required_str(record, "event_id").to_owned(),
        revision: record["revision"]
            .as_u64()
            .and_then(|revision| u32::try_from(revision).ok())
            .expect("A01 revision fits u32"),
        identity: ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some(required_str(identity, "session_id").to_owned()),
            worker_id: identity
                .get("worker_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            turn_id: identity
                .get("turn_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            operation_id: identity
                .get("operation_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
        },
        observed_at_unix_ns,
        kind,
    }
}

fn required_str<'a>(value: &'a Value, field: &str) -> &'a str {
    value[field]
        .as_str()
        .unwrap_or_else(|| panic!("A01 producer field {field:?} must be a string"))
}

fn actual_projection_digest(source_id: &str, observations: &[StoredObservation]) -> Value {
    let mut observations = observations.iter().collect::<Vec<_>>();
    observations.sort_by(|left, right| {
        (&left.event_id, left.revision).cmp(&(&right.event_id, right.revision))
    });
    let mut digest = Sha256::new();
    let mut by_kind = BTreeMap::<String, usize>::new();
    for observation in &observations {
        let fact = serde_json::to_value(&observation.kind).expect("serialize A01 fact");
        let kind = fact["kind"].as_str().expect("A01 kind discriminator");
        *by_kind.entry(kind.to_owned()).or_default() += 1;
        let projection = json!([
            observation.event_id,
            observation.revision,
            observation.observed_at_unix_ns,
            "session",
            observation.identity.session_id,
            observation.identity.worker_id,
            observation.identity.turn_id,
            observation.identity.operation_id,
            fact,
            null
        ]);
        let encoded = serde_json::to_vec(&projection).expect("encode A01 projected fact");
        digest.update(b"[");
        digest.update(serde_json::to_vec(source_id).expect("encode A01 source ID"));
        digest.update(b",");
        digest.update(&encoded[1..]);
        digest.update(b"\n");
    }
    json!({
        "logical_sha256": format!("{:x}", digest.finalize()),
        "rows": observations.len(),
        "by_kind": by_kind,
    })
}

fn expected_projection_contract(profile: Profile, source_id: &str) -> Value {
    const SCRIPT: &str = r#"
import hashlib
import json
import sys
from collections import Counter
from storage_v2 import expected, source

request = json.loads(sys.argv[1])
config = {
    "mode": request["mode"],
    "seed": request["seed"],
    "sessions": request["sessions"],
    "records": request["records"],
}
facts = list(expected.adapter_facts(config))
facts.sort(key=lambda row: (row[0], row[1]))
digest = hashlib.sha256()
prefix = b"[" + source.canonical(request["source_id"]) + b","
for fact in facts:
    encoded = source.canonical(list(fact))
    digest.update(prefix + encoded[1:] + b"\n")
print(json.dumps({
    "logical_sha256": digest.hexdigest(),
    "rows": len(facts),
    "by_kind": dict(Counter(fact[8]["kind"] for fact in facts)),
}, sort_keys=True))
"#;
    let scripts = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../scripts")
        .canonicalize()
        .expect("locate A01 expected projection module");
    let python = std::env::var_os("AGENTURM_PYTHON").unwrap_or_else(|| "python3".into());
    let request = json!({
        "mode": profile.mode,
        "seed": A01_SEED,
        "sessions": profile.source_sessions(),
        "records": profile.per_source(),
        "source_id": source_id,
    });
    let output = Command::new(python)
        .arg("-B")
        .arg("-c")
        .arg(SCRIPT)
        .arg(serde_json::to_string(&request).expect("encode A01 expected projection request"))
        .current_dir(scripts)
        .output()
        .expect("run A01 expected projection contract");
    assert!(
        output.status.success(),
        "A01 expected projection failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("decode A01 expected projection evidence")
}

struct ProducerProcess<'a> {
    child: &'a mut Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    finished: bool,
}

impl<'a> ProducerProcess<'a> {
    fn new(child: &'a mut Child) -> Self {
        Self {
            stdin: child.stdin.take().expect("A01 producer stdin"),
            stdout: child.stdout.take().expect("A01 producer stdout"),
            child,
            finished: false,
        }
    }

    fn send(&mut self, value: &Value) {
        let body = serde_json::to_vec(value).expect("encode A01 protocol request");
        assert!(body.len() <= A01_FRAME_BYTES);
        self.stdin
            .write_all(&(body.len() as u32).to_be_bytes())
            .and_then(|()| self.stdin.write_all(&body))
            .and_then(|()| self.stdin.flush())
            .expect("write A01 protocol request");
    }

    fn receive(&mut self) -> Value {
        let mut prefix = [0; 4];
        self.stdout
            .read_exact(&mut prefix)
            .expect("read A01 protocol frame size");
        let size = u32::from_be_bytes(prefix) as usize;
        assert!((1..=A01_FRAME_BYTES).contains(&size));
        let mut body = vec![0; size];
        self.stdout
            .read_exact(&mut body)
            .expect("read A01 protocol frame");
        serde_json::from_slice(&body).expect("decode A01 protocol frame JSON")
    }

    fn finish(&mut self) {
        let status = self
            .child
            .wait()
            .unwrap_or_else(|error| panic!("wait for A01 source producer: {error}"));
        self.finished = true;
        assert!(status.success(), "A01 source producer exited with {status}");
    }
}

impl Drop for ProducerProcess<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn database_inventory(connection: &Connection) -> Value {
    let journal_mode: String = pragma(connection, "journal_mode");
    let synchronous: i64 = pragma(connection, "synchronous");
    let wal_autocheckpoint: i64 = pragma(connection, "wal_autocheckpoint");
    let page_size: i64 = pragma(connection, "page_size");
    let page_count: i64 = pragma(connection, "page_count");
    let freelist_count: i64 = pragma(connection, "freelist_count");
    let retention_state = connection
        .prepare(
            "SELECT singleton, cutoff_unix_ns, snapshot_offset, minimum_snapshot_id
             FROM agenturm_retention_state ORDER BY singleton",
        )
        .expect("prepare SQLite retention-state evidence")
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })
        .expect("query SQLite retention-state evidence")
        .map(|row| row.expect("read SQLite retention-state evidence"))
        .collect::<Vec<_>>();
    let mut statement = connection
        .prepare(
            "SELECT name FROM sqlite_schema
             WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .expect("list SQLite fixture tables");
    let tables = statement
        .query_map([], |row| row.get::<_, String>(0))
        .expect("query SQLite fixture table list")
        .map(|row| row.expect("read SQLite fixture table name"))
        .map(|name| {
            let escaped = name.replace('"', "\"\"");
            let sql = format!("SELECT COUNT(*) FROM \"{escaped}\"");
            let rows: i64 = connection
                .query_row(&sql, [], |row| row.get(0))
                .expect("count SQLite fixture table rows");
            (name, rows)
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    json!({
        "journal_mode": journal_mode,
        "synchronous": synchronous,
        "wal_autocheckpoint": wal_autocheckpoint,
        "page_size": page_size,
        "page_count": page_count,
        "freelist_count": freelist_count,
        "retention_state": retention_state,
        "tables": tables,
    })
}

fn pragma<T: rusqlite::types::FromSql>(connection: &Connection, name: &str) -> T {
    connection
        .pragma_query_value(None, name, |row| row.get(0))
        .unwrap_or_else(|error| panic!("read SQLite PRAGMA {name}: {error}"))
}

fn seal_sqlite_files(live_database: &Path, destination: &Path) {
    let filename = live_database.file_name().expect("database filename");
    let mut required = 0usize;
    for suffix in ["", "-wal", "-shm"] {
        let mut source_name = filename.to_os_string();
        source_name.push(suffix);
        let source = live_database.with_file_name(source_name);
        if suffix.is_empty() || source.exists() {
            let target = destination.join(source.file_name().expect("SQLite file name"));
            fs::copy(&source, &target).unwrap_or_else(|error| {
                panic!(
                    "seal SQLite file {} to {}: {error}",
                    source.display(),
                    target.display()
                )
            });
            File::open(&target)
                .and_then(|file| file.sync_all())
                .expect("sync sealed SQLite file");
            if !suffix.is_empty() {
                required += 1;
            }
        }
    }
    assert_eq!(
        required, 2,
        "preserve both WAL and SHM sidecars for profiler snapshots"
    );
    File::open(destination)
        .and_then(|directory| directory.sync_all())
        .expect("sync sealed SQLite snapshot directory");
}

fn verify_sealed_snapshot(database: &Path) -> Value {
    let connection = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap_or_else(|error| {
            panic!(
                "open sealed SQLite snapshot {}: {error}",
                database.display()
            )
        });
    let tables = table_inventory(&connection);
    let observations = table_rows(&connection, "agenturm_observations");
    let receipts = table_rows(&connection, "agenturm_ingest_receipts");
    json!({
        "observations": observations,
        "receipts": receipts,
        "tables": tables,
    })
}

fn table_rows(connection: &Connection, table: &str) -> i64 {
    connection
        .query_row(&format!("SELECT COUNT(*) FROM \"{table}\""), [], |row| {
            row.get(0)
        })
        .unwrap_or_else(|error| panic!("count sealed table {table}: {error}"))
}

fn snapshot_file_inventory(directory: &Path) -> Value {
    let mut files = serde_json::Map::new();
    for name in ["history.sqlite", "history.sqlite-wal", "history.sqlite-shm"] {
        let path = directory.join(name);
        let contents = fs::read(&path)
            .unwrap_or_else(|error| panic!("read sealed file {}: {error}", path.display()));
        files.insert(
            name.to_owned(),
            json!({
                "bytes": contents.len(),
                "sha256": format!("{:x}", Sha256::digest(&contents)),
            }),
        );
    }
    Value::Object(files)
}

fn table_inventory(connection: &Connection) -> Value {
    let mut statement = connection
        .prepare(
            "SELECT name FROM sqlite_schema
             WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .expect("list sealed SQLite fixture tables");
    let tables = statement
        .query_map([], |row| row.get::<_, String>(0))
        .expect("query sealed SQLite fixture table list")
        .map(|row| row.expect("read sealed SQLite fixture table name"))
        .map(|name| {
            let escaped = name.replace('"', "\"\"");
            let sql = format!("SELECT COUNT(*) FROM \"{escaped}\"");
            let rows: i64 = connection
                .query_row(&sql, [], |row| row.get(0))
                .expect("count sealed SQLite fixture table rows");
            (name, rows)
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    json!(tables)
}

fn value_sha256<T: serde::Serialize>(value: &T) -> String {
    let encoded = serde_json::to_vec(value).expect("serialize logical read evidence");
    format!("{:x}", Sha256::digest(encoded))
}

fn write_report(output_root: &Path, profiles: &[Value]) {
    let report = json!({
        "schema": "agenturm-storage-v2-c10-disk-qualification/1",
        "qualification": "synthetic-only; no production dispatch, migration, or retention change",
        "seed": A01_SEED,
        "profiles": profiles,
        "unsupported": [
            "A01 full standard, large, tool-heavy, telemetry-heavy, payload-heavy, and long-id workloads",
            "OTLP ingestion, telemetry payloads, linked traces, host inventory, retention pruning, and migration",
            "production runtime collection/decoder path; batches come from the checked-in A01 source.py framed producer and are admitted directly to both stores"
        ],
    });
    write_json_atomic(&output_root.join("report.json"), &report);
}

fn write_json_atomic(path: &Path, value: &Value) {
    let temporary = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec_pretty(value).expect("serialize qualification report");
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .expect("create new qualification report temporary");
    file.write_all(&bytes).expect("write qualification report");
    file.sync_all().expect("sync qualification report");
    fs::rename(&temporary, path).expect("publish qualification report");
}

#[test]
fn c10_disk_constructor_refuses_existing_database_and_sidecars() {
    let root = temp_directory();
    let database = root.join("operator.sqlite");
    fs::write(&database, b"preserve operator bytes").expect("write sentinel database");
    assert!(SyntheticCandidateFixture::create_new_disk(&database).is_err());
    assert_eq!(
        fs::read(&database).expect("operator database remains"),
        b"preserve operator bytes"
    );

    let sidecar_database = root.join("fresh.sqlite");
    fs::write(
        format!("{}-wal", sidecar_database.display()),
        b"preserve operator sidecar",
    )
    .expect("write sentinel sidecar");
    assert!(SyntheticCandidateFixture::create_new_disk(&sidecar_database).is_err());
    assert!(!sidecar_database.exists());
    assert_eq!(
        fs::read(format!("{}-wal", sidecar_database.display())).expect("operator WAL remains"),
        b"preserve operator sidecar"
    );
    fs::remove_dir_all(root).expect("remove only test-owned temporary directory");
}

fn temp_directory() -> PathBuf {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock")
        .as_nanos();
    let path = Path::new("/tmp/opencode").join(format!(
        "agenturm-c10-disk-test-{}-{nonce}",
        std::process::id()
    ));
    create_private_dir(&path);
    path
}
