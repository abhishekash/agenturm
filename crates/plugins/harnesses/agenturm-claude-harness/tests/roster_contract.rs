//! Harness-local contract fixture for the exported Claude Code roster reader.
//!
//! This exercises the public `SESSION_ROSTER` registration and typed
//! projection through `LabelRead` with a P-003-shaped synthetic transcript.
//! It intentionally does not stand in for shared application registration or
//! end-to-end cockpit coverage (owned by D-010).

use agenturm_claude_harness::{
    ClaudeSessionProjection, ROSTER_FORMAT, SESSION_ROSTER, project_session,
};
use agenturm_roster_api::{LabelRead, SessionLabel};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

const CLAUDE_SESSION: &str = "shared-session-003";
const CLAUDE_TITLE: &str = "Claude explicit title";
const CLAUDE_PROMPT: &str = "review the synthetic Claude handoff CLAUDE_SENTINEL_91bc";
const CLAUDE_SENTINEL: &str = "CLAUDE_SENTINEL_91bc";
const WORKSPACE_SUFFIX: &str = "workspaces/draft review – ünïcode";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "agenturm-claude-contract-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        // Canonicalize the trusted test root on Darwin (/var -> /private/var).
        Self(root.canonicalize().unwrap())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

struct Fixture {
    scratch: Scratch,
    path: PathBuf,
    cursor: String,
}

impl Fixture {
    fn new() -> Self {
        let scratch = Scratch::new();
        let workspace = scratch.0.join(WORKSPACE_SUFFIX);
        let path = scratch
            .0
            .join("home/.claude/projects/workspaces-draft-review/11111111-2222-3333-4444-555555555555.jsonl");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let line = |value: serde_json::Value| format!("{value}\n");
        let transcript = [
            line(json!({"type": "summary", "sessionId": CLAUDE_SESSION})),
            line(json!({
                "type": "user", "sessionId": CLAUDE_SESSION, "uuid": "claude-turn-001",
                "timestamp": "2026-11-20T12:00:00Z", "cwd": workspace.to_string_lossy(),
                "message": {"role": "user", "content": CLAUDE_PROMPT},
            })),
            line(json!({
                "type": "user", "sessionId": CLAUDE_SESSION, "uuid": "claude-meta-001",
                "isMeta": true, "timestamp": "2026-11-20T12:00:01Z",
                "message": {"role": "user", "content": "synthetic metadata"},
            })),
            line(json!({
                "type": "custom-title", "sessionId": CLAUDE_SESSION,
                "customTitle": CLAUDE_TITLE,
            })),
            line(json!({
                "type": "ai-title", "sessionId": CLAUDE_SESSION,
                "aiTitle": "Claude inferred title",
            })),
        ]
        .concat();
        fs::write(&path, &transcript).unwrap();
        let stamp = fs::metadata(&path).unwrap();
        let header = transcript.split_inclusive('\n').next().unwrap();
        let hash = |bytes: &[u8]| format!("{:x}", Sha256::digest(bytes));
        let cursor = format!(
            "v2:{}:{}:{}:{}:{}:{}:",
            stamp.dev(),
            stamp.ino(),
            transcript.len(),
            hash(transcript.as_bytes()),
            hash(header.as_bytes()),
            hash(b"fixture"),
        );
        Self {
            scratch,
            path,
            cursor,
        }
    }

    fn owners(&self, session: &str, worker: Option<&str>) -> BTreeMap<String, Option<String>> {
        BTreeMap::from([(session.to_owned(), worker.map(str::to_owned))])
    }
}

#[test]
fn exported_registration_labels_p003_claude_fixture_and_denies_wrong_owner() {
    assert_eq!(ROSTER_FORMAT, "claude-transcript/1");
    assert_eq!(SESSION_ROSTER.reader.format, "claude-transcript/1");
    assert_eq!(
        SESSION_ROSTER.reader.default_plugin,
        "example.rust-claude-harness"
    );
    assert!(SESSION_ROSTER.reader.companions_current.is_none());
    assert!(SESSION_ROSTER.witnessed.is_none());

    let fixture = Fixture::new();
    let owners = fixture.owners(CLAUDE_SESSION, None);
    let mut file = fs::File::open(&fixture.path).unwrap();
    let mut budget = u64::MAX;
    let labels = (SESSION_ROSTER.reader.read)(LabelRead {
        path: &fixture.path,
        file: &mut file,
        cursor: &fixture.cursor,
        owners: &owners,
        byte_budget: &mut budget,
    });
    let label = &labels[CLAUDE_SESSION];
    assert_eq!(label.title.as_deref(), Some(CLAUDE_TITLE));
    assert_eq!(
        label.workspace.as_deref(),
        Some(
            fixture
                .scratch
                .0
                .join(WORKSPACE_SUFFIX)
                .to_string_lossy()
                .as_ref()
        )
    );
    assert!(!label.partial_title);
    assert!(label.updated_at_unix_ns.is_some());
    assert!(!format!("{label:?}").contains(CLAUDE_SENTINEL));

    let mut file = fs::File::open(&fixture.path).unwrap();
    let mut budget = u64::MAX;
    let projections = project_session(LabelRead {
        path: &fixture.path,
        file: &mut file,
        cursor: &fixture.cursor,
        owners: &owners,
        byte_budget: &mut budget,
    });
    assert_eq!(
        projections[CLAUDE_SESSION],
        ClaudeSessionProjection {
            label: SessionLabel {
                title: Some(CLAUDE_TITLE.into()),
                workspace: Some(
                    fixture
                        .scratch
                        .0
                        .join(WORKSPACE_SUFFIX)
                        .to_string_lossy()
                        .into_owned()
                ),
                partial_title: false,
                updated_at_unix_ns: label.updated_at_unix_ns,
            },
            agent_name: None,
            inferred_title: None,
        }
    );
    assert!(!format!("{:?}", projections[CLAUDE_SESSION]).contains(CLAUDE_SENTINEL));

    // Negative owner cases: another session, or the same session under a
    // worker identity that does not match the transcript header, must not
    // borrow the parent label.
    for wrong in [
        fixture.owners("another-session-003", None),
        fixture.owners(CLAUDE_SESSION, Some("wrong-worker")),
    ] {
        let mut file = fs::File::open(&fixture.path).unwrap();
        let mut budget = u64::MAX;
        let denied = (SESSION_ROSTER.reader.read)(LabelRead {
            path: &fixture.path,
            file: &mut file,
            cursor: &fixture.cursor,
            owners: &wrong,
            byte_budget: &mut budget,
        });
        assert!(denied.is_empty());
        let mut file = fs::File::open(&fixture.path).unwrap();
        let mut budget = u64::MAX;
        let denied_projection = project_session(LabelRead {
            path: &fixture.path,
            file: &mut file,
            cursor: &fixture.cursor,
            owners: &wrong,
            byte_budget: &mut budget,
        });
        assert!(denied_projection.is_empty());
    }
}
