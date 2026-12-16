//! Pi native roster reader over the P-003 synthetic macOS fixture.
//!
//! The reader is exported from the Pi harness crate and composed by the
//! app's shared `pi-session-info/1` registration. These tests exercise it on
//! Linux and Darwin without any real home directory or production session.

#![cfg(any(target_os = "linux", target_os = "macos"))]

#[allow(dead_code)]
#[path = "support/macos_fixtures.rs"]
mod macos_fixtures;

use agenturm_roster_api::{LabelRead, Labels};
use macos_fixtures::*;
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

const BUDGET: u64 = 32 * 1024 * 1024;

fn cursor_for(path: &Path, prefix: &[u8]) -> String {
    let stamp = fs::metadata(path).unwrap();
    let header = prefix
        .split_inclusive(|byte| *byte == b'\n')
        .next()
        .unwrap_or(prefix);
    let hex = |bytes: &[u8]| {
        use sha2::{Digest, Sha256};
        format!("{:x}", Sha256::digest(bytes))
    };
    format!(
        "v2:{}:{}:{}:{}:{}:{}:",
        stamp.dev(),
        stamp.ino(),
        prefix.len(),
        hex(prefix),
        hex(header),
        hex(b"fixture"),
    )
}

fn read(path: &Path, cursor: &str, owners: &BTreeMap<String, Option<String>>) -> Labels {
    let mut file = fs::File::open(path).unwrap();
    let mut budget = BUDGET;
    (agenturm_pi_harness::SESSION_LABELS.read)(LabelRead {
        path,
        file: &mut file,
        cursor,
        owners,
        byte_budget: &mut budget,
    })
}

fn project(
    path: &Path,
    cursor: &str,
    owners: &BTreeMap<String, Option<String>>,
) -> BTreeMap<String, agenturm_pi_harness::PiSessionProjection> {
    let mut file = fs::File::open(path).unwrap();
    let mut budget = BUDGET;
    agenturm_pi_harness::project_session(LabelRead {
        path,
        file: &mut file,
        cursor,
        owners,
        byte_budget: &mut budget,
    })
}

fn owner(session: &str, worker: Option<&str>) -> BTreeMap<String, Option<String>> {
    BTreeMap::from([(session.to_owned(), worker.map(str::to_owned))])
}

#[test]
fn registered_pi_reader_returns_exact_committed_title_and_project_in_a_custom_root() {
    let fixture = FixtureRoot::build();
    let workspace = fixture.workspace().to_string_lossy().into_owned();
    let path = fixture.source_root("pi");
    assert!(path.starts_with(fixture.root()));
    let committed = fs::read(&path).unwrap();
    let cursor = cursor_for(&path, &committed);
    let labels = read(&path, &cursor, &owner(PI_SESSION, None));
    assert_eq!(labels.len(), 1);
    let label = &labels[PI_SESSION];
    assert_eq!(label.title.as_deref(), Some(PI_TITLE));
    assert_eq!(label.workspace.as_deref(), Some(workspace.as_str()));
    assert!(!label.partial_title);
    assert!(!label.title.as_deref().unwrap().contains(PI_SENTINEL));
    assert!(!label.title.as_deref().unwrap().contains(PI_PROMPT));

    // Missing explicit title keeps the session's verified workspace context.
    let unnamed_path = fixture.pi_unnamed_root();
    let unnamed = fs::read(&unnamed_path).unwrap();
    let unnamed_cursor = cursor_for(&unnamed_path, &unnamed);
    let labels = read(
        &unnamed_path,
        &unnamed_cursor,
        &owner(PI_UNNAMED_SESSION, None),
    );
    assert_eq!(labels.len(), 1);
    assert_eq!(labels[PI_UNNAMED_SESSION].title, None);
    assert_eq!(
        labels[PI_UNNAMED_SESSION].workspace.as_deref(),
        Some(workspace.as_str())
    );
    assert!(!labels[PI_UNNAMED_SESSION].partial_title);
}

#[test]
fn registered_pi_reader_refuses_wrong_owner_uncommitted_rename_and_same_length_edit() {
    let fixture = FixtureRoot::build();
    let path = fixture.source_root("pi");
    let committed = fs::read(&path).unwrap();
    let cursor = cursor_for(&path, &committed);

    assert!(read(&path, &cursor, &owner("another-session-003", None)).is_empty());
    assert!(
        read(
            &path,
            &cursor,
            &owner(PI_SESSION, Some("sibling-worker-003"))
        )
        .is_empty()
    );

    // A later appended rename is uncommitted for the older prefix cursor.
    let mut extended = fs::OpenOptions::new().append(true).open(&path).unwrap();
    serde_json::to_writer(
        &mut extended,
        &serde_json::json!({
            "type": "session_info", "sessionId": PI_SESSION,
            "name": "Uncommitted Pi rename",
        }),
    )
    .unwrap();
    extended.write_all(b"\n").unwrap();
    drop(extended);
    let prefix = read(&path, &cursor, &owner(PI_SESSION, None));
    assert_eq!(prefix.len(), 1);
    assert_eq!(prefix[PI_SESSION].title.as_deref(), Some(PI_TITLE));
    assert!(!prefix[PI_SESSION].partial_title);

    let appended = fs::read(&path).unwrap();
    let appended_cursor = cursor_for(&path, &appended);
    let full = read(&path, &appended_cursor, &owner(PI_SESSION, None));
    assert_eq!(
        full[PI_SESSION].title.as_deref(),
        Some("Uncommitted Pi rename")
    );

    // An equally long rewrite after commit cannot supply a label.
    let needle = PI_TITLE.as_bytes();
    let at = appended
        .windows(needle.len())
        .position(|window| window == needle)
        .expect("fixture title present");
    let mut same_length = appended.clone();
    same_length[at + needle.len() - 1] = b'!';
    assert_eq!(same_length.len(), appended.len());
    fs::write(&path, &same_length).unwrap();
    assert!(read(&path, &appended_cursor, &owner(PI_SESSION, None)).is_empty());
}

#[test]
fn registered_pi_reader_ignores_wrong_worker_title_without_dropping_session_context() {
    let fixture = FixtureRoot::build().variant_wrong_worker();
    let path = fixture.source_root("pi");
    let transcript = fs::read(&path).unwrap();
    let cursor = cursor_for(&path, &transcript);
    let labels = read(&path, &cursor, &owner(PI_SESSION, None));
    assert_eq!(labels.len(), 1);
    assert_eq!(labels[PI_SESSION].title, None);
    let workspace = labels[PI_SESSION]
        .workspace
        .as_deref()
        .expect("verified Pi header cwd survives withheld title");
    assert!(workspace.ends_with(WORKSPACE_SUFFIX), "{workspace}");
    assert!(!labels[PI_SESSION].partial_title);
}

#[test]
fn exported_pi_rich_projection_keeps_explicit_title_and_default_disabled_inference_separate() {
    let fixture = FixtureRoot::build();
    let workspace = fixture.workspace().to_string_lossy().into_owned();
    let path = fixture.source_root("pi");
    let committed = fs::read(&path).unwrap();
    let cursor = cursor_for(&path, &committed);
    let owners = owner(PI_SESSION, None);
    let projections = project(&path, &cursor, &owners);
    assert_eq!(projections.len(), 1);
    let projection = &projections[PI_SESSION];
    assert_eq!(projection.label.title.as_deref(), Some(PI_TITLE));
    assert_eq!(
        projection.label.workspace.as_deref(),
        Some(workspace.as_str())
    );
    assert_eq!(projection.inferred_title, None);
    assert!(!projection.label.partial_title);
    assert!(!format!("{projection:?}").contains(PI_SENTINEL));
    assert!(project(&path, &cursor, &owner("another-session-003", None)).is_empty());
    assert!(
        project(
            &path,
            &cursor,
            &owner(PI_SESSION, Some("sibling-worker-003"))
        )
        .is_empty()
    );

    let unnamed_path = fixture.pi_unnamed_root();
    let unnamed = fs::read(&unnamed_path).unwrap();
    let unnamed_cursor = cursor_for(&unnamed_path, &unnamed);
    let unnamed_owners = owner(PI_UNNAMED_SESSION, None);
    let unnamed_projection = project(&unnamed_path, &unnamed_cursor, &unnamed_owners);
    assert_eq!(unnamed_projection.len(), 1);
    assert_eq!(unnamed_projection[PI_UNNAMED_SESSION].label.title, None);
    assert_eq!(unnamed_projection[PI_UNNAMED_SESSION].inferred_title, None);
    assert_eq!(
        unnamed_projection[PI_UNNAMED_SESSION]
            .label
            .workspace
            .as_deref(),
        Some(workspace.as_str())
    );
}
