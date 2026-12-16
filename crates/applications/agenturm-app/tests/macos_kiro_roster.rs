//! Dedicated Kiro registered-reader checks on Linux and macOS using the
//! synthetic P-003 fixture. Kiro's supported local transcript schema carries
//! no explicit title or recorded project field, so exact owners project no
//! labels and keep their stable host ID fallback.

#![cfg(any(target_os = "linux", target_os = "macos"))]

#[allow(dead_code)]
#[path = "support/macos_fixtures.rs"]
mod macos_fixtures;

use agenturm_kiro_harness::SESSION_ROSTER;
use agenturm_roster_api::LabelRead;
use agenturm_store::RegularFile;
use macos_fixtures::*;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

fn hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn committed_cursor(path: &Path, worker: Option<&str>) -> String {
    let bytes = fs::read(path).expect("read Kiro fixture member");
    let stamp = fs::metadata(path).expect("stat Kiro fixture member");
    let header_end = bytes
        .iter()
        .position(|byte| *byte == b'\n')
        .expect("Kiro fixture header newline")
        + 1;
    let header_digest = hex(&bytes[..header_end]);
    let path_hash =
        hex(path.to_str().expect("UTF-8 Kiro fixture path").as_bytes())[..16].to_owned();
    let checkpoint = worker.map_or_else(
        || format!("k2:{path_hash}:0:::0::0:"),
        |worker| format!("k2:{path_hash}:1:{worker}::0::0:"),
    );
    format!(
        "v2:{}:{}:{}:{}:{}:{}:{}",
        stamp.dev(),
        stamp.ino(),
        bytes.len(),
        hex(&bytes),
        header_digest,
        hex(format!("{}:{}:{}", stamp.dev(), stamp.ino(), header_digest).as_bytes()),
        checkpoint,
    )
}

fn read_kiro(
    path: &Path,
    cursor: &str,
    owners: &BTreeMap<String, Option<String>>,
) -> agenturm_roster_api::Labels {
    let mut file = RegularFile::open_no_follow(path).expect("open canonical Kiro fixture member");
    let mut budget = 32 * 1024 * 1024;
    (SESSION_ROSTER.reader.read)(LabelRead {
        path,
        file: file.file_mut(),
        cursor,
        owners,
        byte_budget: &mut budget,
    })
}

fn canonical_fixture_paths(fixture: &FixtureRoot) -> (PathBuf, PathBuf) {
    // Resolve the Darwin temp root once (/var -> /private/var) before building
    // descriptor-relative no-follow paths, mirroring configured source roots.
    (
        fs::canonicalize(fixture.source_root("kiro")).expect("canonical Kiro parent path"),
        fs::canonicalize(fixture.kiro_worker_root()).expect("canonical Kiro worker path"),
    )
}

#[test]
fn kiro_p003_parent_and_worker_project_no_invented_label_or_project() {
    assert_eq!(SESSION_ROSTER.reader.format, "kiro-session-messages/1");
    assert_eq!(
        SESSION_ROSTER.reader.default_plugin,
        "example.rust-kiro-harness"
    );
    assert!(SESSION_ROSTER.witnessed.is_none());

    let fixture = FixtureRoot::build();
    let provider = fixture.provider("kiro");
    assert_eq!(provider.title, None, "P-003 Kiro fixture records no title");
    assert_eq!(provider.session_id, KIRO_SESSION);
    assert_ne!(KIRO_SESSION, KIRO_WORKER);
    let (parent, worker) = canonical_fixture_paths(&fixture);
    assert!(fs::read_to_string(&parent).unwrap().contains(KIRO_SENTINEL));
    assert!(
        fs::read_to_string(&worker)
            .unwrap()
            .contains("kiro worker prompt second")
    );

    let parent_cursor = committed_cursor(&parent, None);
    let worker_cursor = committed_cursor(&worker, Some(KIRO_WORKER));
    let parent_owners = BTreeMap::from([(KIRO_SESSION.to_owned(), None)]);
    let worker_owners = BTreeMap::from([(KIRO_WORKER.to_owned(), Some(KIRO_WORKER.to_owned()))]);

    // Exact admitted owners project no native title/project fields; the host
    // keeps its stable parent and worker session IDs as the display fallback.
    let parent_labels = read_kiro(&parent, &parent_cursor, &parent_owners);
    let worker_labels = read_kiro(&worker, &worker_cursor, &worker_owners);
    assert!(
        parent_labels.is_empty(),
        "Kiro parent has no native label: {parent_labels:?}"
    );
    assert!(
        worker_labels.is_empty(),
        "Kiro worker has no native label: {worker_labels:?}"
    );
    let rendered = format!("{parent_labels:?}{worker_labels:?}");
    assert!(!rendered.contains(KIRO_SENTINEL));
    assert!(!rendered.contains(KIRO_PROMPT));
    assert!(!rendered.contains(&fixture.workspace().to_string_lossy().to_string()));
}

#[test]
fn kiro_p003_negative_owner_rewritten_and_replaced_sources_withhold_labels() {
    let fixture = FixtureRoot::build();
    let (parent, worker) = canonical_fixture_paths(&fixture);
    let parent_cursor = committed_cursor(&parent, None);
    let worker_cursor = committed_cursor(&worker, Some(KIRO_WORKER));

    // Negative owner cases: mismatched worker for parent, parent-only owner
    // for worker, and a session key belonging to another source.
    let parent_wrong_worker = BTreeMap::from([(
        KIRO_SESSION.to_owned(),
        Some("mismatched-worker".to_owned()),
    )]);
    assert!(
        read_kiro(&parent, &parent_cursor, &parent_wrong_worker).is_empty(),
        "mismatched worker must withhold Kiro labels"
    );
    let worker_without_worker = BTreeMap::from([(KIRO_WORKER.to_owned(), None)]);
    assert!(
        read_kiro(&worker, &worker_cursor, &worker_without_worker).is_empty(),
        "worker source requires its exact worker owner"
    );
    let unrelated_owner = BTreeMap::from([("sess_other_source".to_owned(), None)]);
    assert!(
        read_kiro(&parent, &parent_cursor, &unrelated_owner).is_empty(),
        "unrelated source owner must not consume another source"
    );

    // Same-length rewrite after collection: the old cursor proof no longer
    // matches committed bytes and delivers no label.
    let original = fs::read(&parent).expect("read Kiro parent before mutation");
    let needle = KIRO_SENTINEL.as_bytes();
    let at = original
        .windows(needle.len())
        .position(|window| window == needle)
        .expect("Kiro sentinel in fixture");
    let mut rewritten = original.clone();
    rewritten[at + needle.len() - 1] = b'9';
    assert_eq!(rewritten.len(), original.len());
    fs::write(&parent, &rewritten).expect("rewrite committed Kiro bytes");
    let exact_parent = BTreeMap::from([(KIRO_SESSION.to_owned(), None)]);
    assert!(
        read_kiro(&parent, &parent_cursor, &exact_parent).is_empty(),
        "rewritten Kiro source must not project from the stale cursor"
    );

    // Replacement with a fresh file at the same path refuses the old inode.
    fs::remove_file(&parent).expect("remove rewritten Kiro source");
    fs::write(&parent, &original).expect("replace Kiro source with same bytes");
    assert!(
        read_kiro(&parent, &parent_cursor, &exact_parent).is_empty(),
        "replaced Kiro source must withhold labels"
    );
    let fresh_cursor = committed_cursor(&parent, None);
    assert!(
        read_kiro(&parent, &fresh_cursor, &exact_parent).is_empty(),
        "fresh collection still has no Kiro native label"
    );
}
