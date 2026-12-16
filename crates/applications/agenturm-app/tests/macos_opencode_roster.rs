//! Exercises the exported OpenCode roster registration over the P-003 synthetic
//! macOS fixture with a test-only canonical (Darwin /var-safe) scratch root.

#[allow(dead_code)]
#[path = "support/macos_fixtures.rs"]
mod macos_fixtures;

use agenturm_kernel::{
    ExtensionId, Observation, ObservationIdentity, ObservationKind, ReadSnapshot,
};
use agenturm_opencode_harness::SESSION_ROSTER;
use agenturm_roster_api::{LabelRead, Labels};
use agenturm_store::{ObservationBatch, RegularFile, SessionQuery, Store};
use macos_fixtures::*;
use rusqlite::Connection;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

fn canonical_fixture() -> FixtureRoot {
    // On Darwin temp_dir() is under /var, a symlink to /private/var.
    // Resolve only the trusted test root before building the fixture; the
    // reader still opens the exact fixture member through RegularFile.
    let base = fs::canonicalize(std::env::temp_dir()).expect("canonicalize test temp root");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos();
    FixtureRoot::build_in(base.join(format!(
        "agenturm-macos-fixtures-d009d-{}-{nonce}",
        std::process::id()
    )))
}

fn observed_at(record: &serde_json::Value) -> u64 {
    record["time_ns"]
        .as_u64()
        .or_else(|| {
            record["time_ns"]
                .as_str()
                .and_then(|text| text.parse().ok())
        })
        .filter(|value| *value > 0)
        .unwrap_or(1)
}

fn session_files(path: &Path) -> Vec<OsString> {
    let mut names = Vec::new();
    let prefix = path
        .file_name()
        .expect("database filename")
        .to_string_lossy()
        .into_owned();
    for entry in fs::read_dir(path.parent().expect("database parent")).expect("read fixture dir") {
        let name = entry.expect("fixture entry").file_name();
        if name.to_string_lossy().starts_with(&prefix) {
            names.push(name);
        }
    }
    names.sort();
    names
}

fn read_labels(
    path: &Path,
    cursor: &str,
    owners: &BTreeMap<String, Option<String>>,
    store: &Store,
    source_id: &ExtensionId,
    snapshot: ReadSnapshot,
) -> Labels {
    let mut regular = RegularFile::open_no_follow(path).expect("open fixture database no-follow");
    let mut budget = u64::MAX;
    let mut remaining = owners.len();
    let mut admit = |session: &str, event: &str| {
        let Some(worker) = owners.get(session) else {
            return false;
        };
        if remaining == 0 {
            return false;
        }
        remaining -= 1;
        store
            .contains_owner_event_at_snapshot(
                source_id,
                session,
                worker.as_deref(),
                event,
                snapshot,
            )
            .unwrap_or(false)
    };
    (SESSION_ROSTER
        .witnessed
        .expect("OpenCode witnessed registration"))(
        LabelRead {
            path,
            file: regular.file_mut(),
            cursor,
            owners,
            byte_budget: &mut budget,
        },
        &mut admit,
    )
}

#[test]
fn opencode_registered_reader_labels_exact_owner_and_denies_wrong_owner() {
    assert_eq!(SESSION_ROSTER.reader.format, "opencode-session-v2/1");
    assert_eq!(SESSION_ROSTER.reader.default_plugin, OPENCODE_PLUGIN_ID);
    assert!(SESSION_ROSTER.witnessed.is_some());
    assert!(SESSION_ROSTER.reader.companions_current.is_some());

    let fixture = canonical_fixture();
    let provider = fixture.provider("opencode");
    let path = fixture.source_root("opencode");
    let source_id = ExtensionId::parse(provider.source_id).expect("fixture source ID");
    let workspace = fixture.workspace().to_string_lossy().into_owned();

    let batch = agenturm_opencode_harness::poll(&path, provider.source_id, "", 256, 1_048_576)
        .expect("poll synthetic OpenCode fixture");
    let cursor = batch["cursor"].as_str().expect("poll cursor").to_owned();
    let records = batch["records"].as_array().expect("poll records");
    let mut observations = Vec::new();
    for session in [OPENCODE_SESSION, OPENCODE_UNNAMED_SESSION] {
        let record = records
            .iter()
            .find(|record| {
                record["kind"] == "lifecycle"
                    && record["identity"]["session_id"].as_str() == Some(session)
            })
            .unwrap_or_else(|| panic!("missing lifecycle record for {session}"));
        observations.push(Observation {
            harness_id: source_id.clone(),
            event_id: record["event_id"].as_str().expect("event ID").to_owned(),
            revision: record["revision"].as_u64().expect("revision") as u32,
            identity: ObservationIdentity::session(session),
            observed_at_unix_ns: observed_at(record),
            kind: ObservationKind::Lifecycle {
                state: "running".into(),
                reason_code: Some("fixture_opencode".into()),
            },
        });
    }
    let history = fixture.history_db();
    let mut writer = Store::open_collector(&history).expect("open fixture history writer");
    let admitted =
        ObservationBatch::from_observations(provider.source_id, None, &cursor, &observations)
            .expect("build observation batch");
    writer.commit_batch(&admitted).expect("commit exact owner");
    drop(writer);
    let store = Store::open_read_only(&history).expect("open fixture history read-only");
    let page = store
        .query_sessions(&SessionQuery::latest(8))
        .expect("query fixture sessions");
    let owners: BTreeMap<String, Option<String>> = page
        .sessions
        .iter()
        .filter(|session| session.harness_id.as_str() == provider.source_id)
        .map(|session| {
            (
                session.session_id.clone(),
                session
                    .lifecycle
                    .as_ref()
                    .and_then(|lifecycle| lifecycle.worker_id.clone()),
            )
        })
        .collect();
    assert!(owners.contains_key(OPENCODE_SESSION), "{owners:?}");
    assert!(owners.contains_key(OPENCODE_UNNAMED_SESSION), "{owners:?}");

    let before = session_files(&path);
    let labels = read_labels(
        &path,
        &cursor,
        &owners,
        &store,
        &source_id,
        page.snapshot_id,
    );
    let named = &labels[OPENCODE_SESSION];
    assert_eq!(named.title.as_deref(), Some(OPENCODE_TITLE));
    assert_eq!(named.workspace.as_deref(), Some(workspace.as_str()));
    assert!(!named.partial_title);
    assert!(named.updated_at_unix_ns.is_some());
    let unnamed = &labels[OPENCODE_UNNAMED_SESSION];
    assert_eq!(unnamed.title, None);
    assert_eq!(unnamed.workspace.as_deref(), Some(workspace.as_str()));
    for label in labels.values() {
        for value in [&label.title, &label.workspace].into_iter().flatten() {
            assert!(!value.contains(OPENCODE_SENTINEL));
            assert!(!value.contains(OPENCODE_PROMPT));
        }
    }
    assert_eq!(session_files(&path), before);
    assert!(SESSION_ROSTER
        .reader
        .companions_current
        .expect("companion checker")(&path, &cursor));

    // Wrong worker for the admitted session and an unrelated session ID on the
    // same source must both receive no native label.
    let wrong_owners = BTreeMap::from([
        (
            OPENCODE_SESSION.to_owned(),
            Some("wrong-worker-003".to_owned()),
        ),
        ("ses_foreign_owner".to_owned(), None),
    ]);
    let denied = read_labels(
        &path,
        &cursor,
        &wrong_owners,
        &store,
        &source_id,
        page.snapshot_id,
    );
    assert!(
        denied.is_empty(),
        "wrong worker or foreign owner must yield no label: {denied:?}"
    );

    // A valid same-epoch database advancement keeps the exact owner's title
    // from the current WAL image; delivery companion validation still passes.
    {
        let native = Connection::open(&path).expect("open fixture WAL writer");
        native
            .execute(
                "UPDATE session_v2 SET title=?1, time_updated=time_updated+1 WHERE id=?2",
                rusqlite::params!["OpenCode renamed title", OPENCODE_SESSION],
            )
            .expect("advance fixture title in WAL");
    }
    assert!(SESSION_ROSTER
        .reader
        .companions_current
        .expect("companion checker")(&path, &cursor));
    let advanced = read_labels(
        &path,
        &cursor,
        &owners,
        &store,
        &source_id,
        page.snapshot_id,
    );
    assert_eq!(
        advanced[OPENCODE_SESSION].title.as_deref(),
        Some("OpenCode renamed title")
    );
    assert_eq!(
        advanced[OPENCODE_SESSION].workspace.as_deref(),
        Some(workspace.as_str())
    );

    // A replacement database with the same session ID is rejected at delivery
    // because its main-file epoch no longer matches the pinned cursor.
    let replacement = fixture.root().join("replacement.db");
    {
        let native = Connection::open(&replacement).expect("create replacement database");
        native
            .execute_batch(
                "CREATE TABLE session_v2(id TEXT PRIMARY KEY, title TEXT,
                   directory TEXT, time_created INTEGER, time_updated INTEGER);
                 INSERT INTO session_v2 VALUES
                   ('ses_003p003', 'Replacement title', '/replacement', 1, 1);",
            )
            .expect("populate replacement database");
    }
    fs::rename(&replacement, &path).expect("replace fixture database");
    assert!(!SESSION_ROSTER
        .reader
        .companions_current
        .expect("companion checker")(&path, &cursor));
    let replaced = read_labels(
        &path,
        &cursor,
        &owners,
        &store,
        &source_id,
        page.snapshot_id,
    );
    assert!(
        replaced.is_empty(),
        "replaced database must deliver no label: {replaced:?}"
    );
}
