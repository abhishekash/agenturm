//! Harness-local contract fixture for the exported Pi roster reader and rich
//! typed projection. The standard registration keeps the original legacy
//! contract, while `project_session` separates explicit verified metadata from
//! opt-in prompt-derived text. Shared application registration is D-010's job.

use agenturm_pi_harness::{
    PiSessionProjection, ROSTER_FORMAT, SESSION_LABELS, SESSION_ROSTER, project_session,
};
use agenturm_roster_api::{LabelRead, SessionLabel};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

const PI_SESSION: &str = "pi-session-003";
const PI_TITLE: &str = "Pi explicit title";
const PI_PROMPT: &str = "review the synthetic Pi handoff PI_SENTINEL_55d0";
const PI_SENTINEL: &str = "PI_SENTINEL_55d0";
const WORKSPACE_SUFFIX: &str = "workspaces/draft review – ünïcode";

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let root = loop {
            let candidate = std::env::temp_dir().join(format!(
                "agenturm-pi-contract-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&candidate) {
                Ok(()) => break candidate,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create Pi contract scratch directory: {error}"),
            }
        };
        // Canonicalize the trusted test root on Darwin (/var -> /private/var).
        Self(root.canonicalize().unwrap())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Fixture {
    scratch: Scratch,
    path: PathBuf,
    unnamed_path: PathBuf,
    cursor: String,
    unnamed_cursor: String,
    workspace: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let scratch = Scratch::new();
        let workspace = scratch.0.join(WORKSPACE_SUFFIX);
        let path = scratch
            .0
            .join("home/.pi/agent/sessions/draft-review/2026-11-20T12-00-00_pi-session-003.jsonl");
        let unnamed_path = scratch
            .0
            .join("home/.pi/agent/sessions/draft-review/2026-11-20T12-00-00_pi-unnamed-003.jsonl");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let line = |value: serde_json::Value| format!("{value}\n");
        let transcript = [
            line(json!({
                "type": "session", "id": PI_SESSION,
                "timestamp": "2026-11-20T12:00:00Z",
                "cwd": workspace.to_string_lossy(),
            })),
            line(json!({
                "type": "session_info", "sessionId": PI_SESSION, "name": PI_TITLE,
            })),
            line(json!({
                "type": "message", "id": "pi-turn-001",
                "timestamp": "2026-11-20T12:00:00Z",
                "message": {"role": "user", "content": PI_PROMPT},
            })),
            line(json!({
                "type": "message", "id": "pi-asst-001",
                "timestamp": "2026-11-20T12:00:01Z",
                "message": {"role": "assistant", "content": []},
            })),
        ]
        .concat();
        fs::write(&path, &transcript).unwrap();
        let cursor = cursor_for(&path, transcript.as_bytes());
        let unnamed = [
            line(json!({
                "type": "session", "id": "pi-unnamed-003",
                "timestamp": "2026-11-20T12:00:00Z",
                "cwd": workspace.to_string_lossy(),
            })),
            line(json!({
                "type": "message", "id": "pi-unnamed-turn-001",
                "timestamp": "2026-11-20T12:00:00Z",
                "message": {"role": "user", "content": "unnamed pi prompt second"},
            })),
        ]
        .concat();
        fs::write(&unnamed_path, &unnamed).unwrap();
        let unnamed_cursor = cursor_for(&unnamed_path, unnamed.as_bytes());
        Self {
            scratch,
            path,
            unnamed_path,
            cursor,
            unnamed_cursor,
            workspace,
        }
    }

    fn owners(&self, session: &str, worker: Option<&str>) -> BTreeMap<String, Option<String>> {
        BTreeMap::from([(session.to_owned(), worker.map(str::to_owned))])
    }
}

fn cursor_for(path: &std::path::Path, prefix: &[u8]) -> String {
    let stamp = fs::metadata(path).unwrap();
    let header = prefix
        .split_inclusive(|byte| *byte == b'\n')
        .next()
        .unwrap_or(prefix);
    let hash = |bytes: &[u8]| format!("{:x}", Sha256::digest(bytes));
    format!(
        "v2:{}:{}:{}:{}:{}:{}:",
        stamp.dev(),
        stamp.ino(),
        prefix.len(),
        hash(prefix),
        hash(header),
        hash(b"fixture"),
    )
}

fn read_labels(
    path: &std::path::Path,
    cursor: &str,
    owners: &BTreeMap<String, Option<String>>,
) -> agenturm_roster_api::Labels {
    let mut file = fs::File::open(path).unwrap();
    let mut budget = u64::MAX;
    (SESSION_LABELS.read)(LabelRead {
        path,
        file: &mut file,
        cursor,
        owners,
        byte_budget: &mut budget,
    })
}

fn read_projection(
    path: &std::path::Path,
    cursor: &str,
    owners: &BTreeMap<String, Option<String>>,
) -> BTreeMap<String, PiSessionProjection> {
    let mut file = fs::File::open(path).unwrap();
    let mut budget = u64::MAX;
    project_session(LabelRead {
        path,
        file: &mut file,
        cursor,
        owners,
        byte_budget: &mut budget,
    })
}

#[test]
fn exported_rich_projection_separates_explicit_metadata_and_denies_wrong_owner() {
    assert_eq!(ROSTER_FORMAT, "pi-session-info/1");
    assert_eq!(SESSION_ROSTER.reader.format, "pi-session-info/1");
    assert_eq!(
        SESSION_ROSTER.reader.default_plugin,
        "example.rust-pi-harness"
    );
    assert_eq!(SESSION_LABELS.format, "pi-session-info/1");
    assert!(SESSION_ROSTER.reader.companions_current.is_none());
    assert!(SESSION_ROSTER.witnessed.is_none());

    let fixture = Fixture::new();
    let workspace = fixture.workspace.to_string_lossy().into_owned();
    let owners = fixture.owners(PI_SESSION, None);
    let labels = read_labels(&fixture.path, &fixture.cursor, &owners);
    let label = &labels[PI_SESSION];
    assert_eq!(label.title.as_deref(), Some(PI_TITLE));
    assert_eq!(label.workspace.as_deref(), Some(workspace.as_str()));
    assert!(!label.partial_title);
    assert!(label.updated_at_unix_ns.is_some());
    assert!(!format!("{label:?}").contains(PI_SENTINEL));

    let projections = read_projection(&fixture.path, &fixture.cursor, &owners);
    assert_eq!(
        projections[PI_SESSION],
        PiSessionProjection {
            label: SessionLabel {
                title: Some(PI_TITLE.into()),
                workspace: Some(workspace.clone()),
                partial_title: false,
                updated_at_unix_ns: label.updated_at_unix_ns,
            },
            inferred_title: None,
        }
    );
    assert!(!format!("{:?}", projections[PI_SESSION]).contains(PI_SENTINEL));

    // Default inference disabled: prompt text stays absent from both paths.
    let unnamed_owners = fixture.owners("pi-unnamed-003", None);
    let unnamed = read_labels(
        &fixture.unnamed_path,
        &fixture.unnamed_cursor,
        &unnamed_owners,
    );
    assert_eq!(unnamed["pi-unnamed-003"].title, None);
    assert_eq!(
        unnamed["pi-unnamed-003"].workspace.as_deref(),
        Some(workspace.as_str())
    );
    let unnamed_projection = read_projection(
        &fixture.unnamed_path,
        &fixture.unnamed_cursor,
        &unnamed_owners,
    );
    assert_eq!(unnamed_projection["pi-unnamed-003"].label.title, None);
    assert_eq!(unnamed_projection["pi-unnamed-003"].inferred_title, None);
    assert_eq!(
        unnamed_projection["pi-unnamed-003"]
            .label
            .workspace
            .as_deref(),
        Some(workspace.as_str())
    );

    // Negative owner cases for both the legacy reader and rich projection.
    for wrong in [
        fixture.owners("another-session-003", None),
        fixture.owners(PI_SESSION, Some("wrong-worker")),
    ] {
        assert!(read_labels(&fixture.path, &fixture.cursor, &wrong).is_empty());
        assert!(read_projection(&fixture.path, &fixture.cursor, &wrong).is_empty());
    }
    assert!(fixture.scratch.0.exists());
}
