//! Kiro roster reader: identity fence without invented labels.
//!
//! Supported local Kiro transcripts (`sess_…/messages.jsonl` and
//! `sess_…/sub-executions/<worker>.jsonl`) have no session header and copy no
//! explicit title or recorded project/cwd field. `session_metadata` only has
//! the supported `displayError` key. The reader still checks Kiro's path
//! identity, exact admitted owner, cursor path hash and committed bytes so a
//! wrong worker, relocated cursor or rewritten source is refused; because the
//! supported schema carries no label or project field, a valid projection is
//! always empty and the source keeps its stable host ID fallback. Directories,
//! prompts, commands, tool fields and unverified sidecars are never parsed as
//! labels.

use agenturm_jsonl_source::cursor_proof;
use agenturm_roster_api::{LabelRead, Labels, Reader, Registration};
use sha2::{Digest, Sha256};
use std::fs::{File, Metadata};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;

use crate::identity::path_identity;

const MAX_HEADER_BYTES: usize = 1024 * 1024;

/// Packaged Kiro transcript format. The reader projects no fields today;
/// D-010 may compose it by this format or by its default plugin id.
pub const SESSION_LABELS: Reader = Reader {
    format: "kiro-session-messages/1",
    default_plugin: "example.rust-kiro-harness",
    read: |request| project(request).unwrap_or_default(),
    companions_current: None,
};

pub const SESSION_ROSTER: Registration = Registration {
    reader: SESSION_LABELS,
    witnessed: None,
};

fn project(request: LabelRead<'_>) -> Option<Labels> {
    let LabelRead {
        path,
        file,
        cursor,
        owners,
        byte_budget,
    } = request;
    let identity = path_identity(path).ok()?;
    let expected_worker = (!identity.worker_id.is_empty()).then(|| identity.worker_id.clone());
    if owners.get(&identity.session_id) != Some(&expected_worker) {
        return None;
    }
    if !cursor_binds_path(cursor, &identity.path_hash) {
        return None;
    }
    verify_committed_prefix(file, cursor, byte_budget)?;
    // No supported Kiro record establishes a title or workspace/project field.
    Some(Labels::new())
}

fn cursor_binds_path(cursor: &str, path_hash: &str) -> bool {
    let Some(payload) = cursor.strip_prefix("v2:") else {
        return false;
    };
    let Some(checkpoint) = payload.splitn(7, ':').nth(6) else {
        return false;
    };
    if let Some(rest) = checkpoint.strip_prefix("k2:") {
        rest.split_once(':')
            .is_some_and(|(hash, _)| hash == path_hash)
    } else {
        checkpoint.strip_prefix('k').is_some_and(|rest| {
            rest.strip_prefix(path_hash)
                .is_some_and(|rest| rest.starts_with(':'))
        })
    }
}

fn verify_committed_prefix(file: &mut File, cursor: &str, byte_budget: &mut u64) -> Option<()> {
    let proof = cursor_proof(cursor).ok()??;
    if proof.version != 2 {
        return None;
    }
    let before = file.metadata().ok()?;
    if !before.is_file()
        || before.nlink() != 1
        || proof.device != before.dev()
        || proof.inode != before.ino()
        || proof.offset == 0
        || proof.offset > before.len()
        || proof.offset > *byte_budget
    {
        return None;
    }
    *byte_budget -= proof.offset;

    file.seek(SeekFrom::Start(0)).ok()?;
    let digest = {
        let mut limited = file.by_ref().take(proof.offset);
        let mut reader = BufReader::new(&mut limited);
        let header = first_line(&mut reader, MAX_HEADER_BYTES)?;
        if format!("{:x}", Sha256::digest(&header)) != proof.header_digest {
            return None;
        }
        let mut hasher = Sha256::new();
        hasher.update(&header);
        let mut remaining = proof.offset.checked_sub(header.len() as u64)?;
        let mut buffer = [0_u8; 64 * 1024];
        while remaining > 0 {
            let want = usize::try_from(remaining.min(buffer.len() as u64)).ok()?;
            let count = reader.read(&mut buffer[..want]).ok()?;
            if count == 0 {
                return None;
            }
            hasher.update(&buffer[..count]);
            remaining -= count as u64;
        }
        format!("{:x}", hasher.finalize())
    };
    if digest != proof.digest {
        return None;
    }
    let after = file.metadata().ok()?;
    same_stamp(&before, &after).then_some(())
}

fn first_line(reader: &mut impl BufRead, limit: usize) -> Option<Vec<u8>> {
    let mut line = Vec::new();
    let count = reader
        .by_ref()
        .take((limit + 1) as u64)
        .read_until(b'\n', &mut line)
        .ok()?;
    (count > 0 && count <= limit && line.last() == Some(&b'\n')).then_some(line)
}

fn same_stamp(before: &Metadata, after: &Metadata) -> bool {
    after.is_file()
        && after.nlink() == 1
        && (
            after.dev(),
            after.ino(),
            after.len(),
            after.mtime(),
            after.mtime_nsec(),
            after.ctime(),
            after.ctime_nsec(),
        ) == (
            before.dev(),
            before.ino(),
            before.len(),
            before.mtime(),
            before.mtime_nsec(),
            before.ctime(),
            before.ctime_nsec(),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_roster_api::{LabelRead, SessionLabel};
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "agenturm-kiro-roster-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&root).unwrap();
            // Darwin temp_dir arrives through /var, a symlink to /private/var.
            // Resolve the trusted test root once before building fixture paths.
            let root = root.canonicalize().unwrap();
            Self(root)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn hex(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    fn path_hash(path: &Path) -> String {
        hex(path.to_str().unwrap().as_bytes())[..16].to_owned()
    }

    fn cursor(path: &Path, identity: &crate::identity::PathIdentity) -> String {
        let bytes = fs::read(path).unwrap();
        let stamp = fs::metadata(path).unwrap();
        let end = bytes.iter().position(|byte| *byte == b'\n').unwrap() + 1;
        let header_digest = hex(&bytes[..end]);
        let generation =
            hex(format!("{}:{}:{}", stamp.dev(), stamp.ino(), header_digest).as_bytes());
        let checkpoint = if identity.worker_id.is_empty() {
            format!("k2:{}:0:::0::0:", identity.path_hash)
        } else {
            format!("k2:{}:1:{}::0::0:", identity.path_hash, identity.worker_id)
        };
        format!(
            "v2:{}:{}:{}:{}:{}:{}:{}",
            stamp.dev(),
            stamp.ino(),
            bytes.len(),
            hex(&bytes),
            header_digest,
            generation,
            checkpoint
        )
    }

    fn write(root: &Path, relative: &str, content: &str) -> PathBuf {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        path
    }

    fn project_at(
        path: &Path,
        cursor: &str,
        owners: &BTreeMap<String, Option<String>>,
    ) -> Option<Labels> {
        let mut file = File::open(path).unwrap();
        let mut budget = 32 * 1024 * 1024;
        project(LabelRead {
            path,
            file: &mut file,
            cursor,
            owners,
            byte_budget: &mut budget,
        })
    }

    fn public_read(path: &Path, cursor: &str, owners: &BTreeMap<String, Option<String>>) -> Labels {
        let mut file = File::open(path).unwrap();
        let mut budget = 32 * 1024 * 1024;
        (SESSION_ROSTER.reader.read)(LabelRead {
            path,
            file: &mut file,
            cursor,
            owners,
            byte_budget: &mut budget,
        })
    }

    fn owners(entries: &[(&str, Option<&str>)]) -> BTreeMap<String, Option<String>> {
        entries
            .iter()
            .map(|(session, worker)| ((*session).to_owned(), worker.map(str::to_owned)))
            .collect()
    }

    #[test]
    fn registration_has_explicit_identity_and_no_witness_requirement() {
        assert_eq!(SESSION_ROSTER.reader.format, "kiro-session-messages/1");
        assert_eq!(
            SESSION_ROSTER.reader.default_plugin,
            "example.rust-kiro-harness"
        );
        assert!(SESSION_ROSTER.reader.companions_current.is_none());
        assert!(SESSION_ROSTER.witnessed.is_none());
        assert_eq!(SESSION_ROSTER.reader.format, SESSION_LABELS.format);
    }

    #[test]
    fn supported_parent_and_worker_schema_projects_no_title_or_project() {
        let scratch = Scratch::new();
        let transcript = concat!(
            "{\"id\":\"kiro-turn-001\",\"timestamp\":\"2026-11-20T12:00:00Z\",",
            "\"payload\":{\"type\":\"user\",\"content\":\"review synthetic KIRO_SENTINEL_8c41\"}}\n",
            "{\"id\":\"meta-title\",\"timestamp\":\"2026-11-20T12:00:01Z\",",
            "\"payload\":{\"type\":\"session_metadata\",\"key\":\"title\",",
            "\"title\":\"Invented Kiro title\",\"cwd\":\"/invented/project\"}}\n",
            "{\"id\":\"meta-cwd\",\"timestamp\":\"2026-11-20T12:00:02Z\",",
            "\"payload\":{\"type\":\"session_metadata\",\"key\":\"cwd\",",
            "\"value\":\"/invented/workspace\"}}\n",
            "{\"id\":\"meta-error\",\"timestamp\":\"2026-11-20T12:00:03Z\",",
            "\"payload\":{\"type\":\"session_metadata\",\"key\":\"displayError\"}}\n",
            "{\"id\":\"spawn\",\"timestamp\":\"2026-11-20T12:00:04Z\",",
            "\"payload\":{\"type\":\"sub_agent_start\",\"subSessionId\":\"worker-003\",",
            "\"prompt\":\"private worker prompt\"}}\n",
        );
        let session = scratch.0.join("sess_003p003");
        let parent = write(&scratch.0, "sess_003p003/messages.jsonl", transcript);
        // Unverified sidecars next to the transcript must never become labels.
        write(
            &scratch.0,
            "sess_003p003/session.json",
            "{\"title\":\"Sidecar title\",\"cwd\":\"/sidecar/project\"}",
        );
        write(
            &scratch.0,
            "sess_003p003/sessions.json",
            "{\"title\":\"Other sidecar title\"}",
        );
        let worker = write(
            &scratch.0,
            "sess_003p003/sub-executions/worker-003.jsonl",
            concat!(
                "{\"id\":\"kiro-worker-turn-001\",\"timestamp\":\"2026-11-20T12:00:05Z\",",
                "\"payload\":{\"type\":\"user\",\"content\":\"worker prompt second\"}}\n",
            ),
        );

        let parent_identity = path_identity(&parent).unwrap();
        assert_eq!(parent_identity.session_id, "sess_003p003");
        assert_eq!(parent_identity.worker_id, "");
        let worker_identity = path_identity(&worker).unwrap();
        assert_eq!(worker_identity.session_id, "worker-003");
        assert_eq!(worker_identity.worker_id, "worker-003");
        assert_ne!(parent_identity.session_id, worker_identity.session_id);
        assert_ne!(parent_identity.path_hash, worker_identity.path_hash);
        assert!(session.is_dir());

        let parent_cursor = cursor(&parent, &parent_identity);
        let worker_cursor = cursor(&worker, &worker_identity);
        assert!(project_at(&parent, &parent_cursor, &owners(&[("sess_003p003", None)])).is_some());
        assert!(
            project_at(
                &worker,
                &worker_cursor,
                &owners(&[("worker-003", Some("worker-003"))])
            )
            .is_some()
        );

        // The public registration reports no native label/project fields.
        let parent_labels =
            public_read(&parent, &parent_cursor, &owners(&[("sess_003p003", None)]));
        assert!(parent_labels.is_empty());
        let worker_labels = public_read(
            &worker,
            &worker_cursor,
            &owners(&[("worker-003", Some("worker-003"))]),
        );
        assert!(worker_labels.is_empty());
        let rendered = format!("{:?}", parent_labels);
        for private in [
            "KIRO_SENTINEL",
            "Invented Kiro title",
            "/invented/project",
            "Sidecar title",
            "worker prompt",
        ] {
            assert!(!rendered.contains(private));
        }
        // Both owners remain distinct and cannot borrow the other's labels.
        assert!(
            project_at(
                &parent,
                &parent_cursor,
                &owners(&[("sess_003p003", Some("worker-003"))])
            )
            .is_none()
        );
        assert!(
            project_at(
                &parent,
                &parent_cursor,
                &owners(&[("worker-003", Some("worker-003"))])
            )
            .is_none()
        );
        assert!(project_at(&worker, &worker_cursor, &owners(&[("worker-003", None)])).is_none());
        assert!(project_at(&worker, &worker_cursor, &owners(&[("sess_003p003", None)])).is_none());
        assert!(project_at(&worker, &worker_cursor, &BTreeMap::new()).is_none());
    }

    #[test]
    fn wrong_path_shape_control_text_and_relocated_cursor_are_refused() {
        let scratch = Scratch::new();
        let row = "{\"id\":\"u1\",\"timestamp\":\"2026-11-20T12:00:00Z\",\"payload\":{\"type\":\"user\"}}\n";
        let cases = [
            ("other/messages.jsonl", "other"),
            ("sess_one/other.jsonl", "sess_one"),
            ("sess_one/sub-executions/worker.txt", "worker"),
            ("sess_one/sub-executions/bad worker.jsonl", "bad worker"),
            ("sess_one/sub-executions/worker\n.jsonl", "worker\n"),
            ("sess_bad\n/messages.jsonl", "sess_bad\n"),
            ("sess_bad\u{7}/messages.jsonl", "sess_bad\u{7}"),
        ];
        for (relative, session) in cases {
            let path = write(&scratch.0, relative, row);
            assert!(
                path_identity(&path).is_err(),
                "accepted unsupported Kiro path {relative}"
            );
            let fake_identity = crate::identity::PathIdentity {
                session_id: session.to_owned(),
                worker_id: if relative.contains("sub-executions") {
                    "worker".to_owned()
                } else {
                    String::new()
                },
                path_hash: path_hash(&path),
            };
            let cursor = cursor(&path, &fake_identity);
            let owner = fake_identity.session_id.clone();
            let worker =
                (!fake_identity.worker_id.is_empty()).then(|| fake_identity.worker_id.clone());
            assert!(
                project_at(&path, &cursor, &owners(&[(&owner, worker.as_deref())])).is_none(),
                "accepted {relative}"
            );
        }
        let relative = Path::new("sess_one/messages.jsonl");
        let mut file = File::open(scratch.0.join(relative)).unwrap_or_else(|_| {
            let path = write(&scratch.0, "sess_one/messages.jsonl", row);
            File::open(path).unwrap()
        });
        let mut budget = 1024;
        assert!(
            project(LabelRead {
                path: relative,
                file: &mut file,
                cursor: "v2:1:1:1:",
                owners: &owners(&[("sess_one", None)]),
                byte_budget: &mut budget,
            })
            .is_none()
        );

        // A cursor issued under one session path cannot be replayed at another.
        let first = write(&scratch.0, "sess_first/messages.jsonl", row);
        let second = write(&scratch.0, "sess_second/messages.jsonl", row);
        let first_identity = path_identity(&first).unwrap();
        let first_cursor = cursor(&first, &first_identity);
        assert!(project_at(&first, &first_cursor, &owners(&[("sess_first", None)])).is_some());
        let second_identity = path_identity(&second).unwrap();
        assert_ne!(first_identity.path_hash, second_identity.path_hash);
        assert!(project_at(&second, &first_cursor, &owners(&[("sess_second", None)])).is_none());
    }

    #[test]
    fn rewritten_truncated_or_replaced_source_and_wrong_cursor_are_refused() {
        let scratch = Scratch::new();
        let original = "{\"id\":\"u1\",\"timestamp\":\"2026-11-20T12:00:00Z\",\"payload\":{\"type\":\"user\"}}\n";
        let path = write(&scratch.0, "sess_replace/messages.jsonl", original);
        let identity = path_identity(&path).unwrap();
        let initial_cursor = cursor(&path, &identity);
        let exact = owners(&[("sess_replace", None)]);
        assert!(project_at(&path, &initial_cursor, &exact).is_some());

        // Same inode and same length with changed committed bytes.
        let rewritten = original.replace("\"u1\"", "\"u2\"");
        assert_eq!(rewritten.len(), original.len());
        fs::write(&path, &rewritten).unwrap();
        assert!(project_at(&path, &initial_cursor, &exact).is_none());
        fs::write(&path, original).unwrap();
        let restored_cursor = cursor(&path, &identity);

        // Truncation invalidates the collected offset.
        fs::write(&path, "").unwrap();
        assert!(project_at(&path, &restored_cursor, &exact).is_none());
        fs::write(&path, original).unwrap();

        // Replacement at the same path with a new inode refuses the old cursor.
        let replacement = scratch.0.join("sess_replace/replacement");
        fs::write(&replacement, original).unwrap();
        fs::rename(&replacement, &path).unwrap();
        assert!(project_at(&path, &restored_cursor, &exact).is_none());

        // A cursor whose checkpoint is for another path or malformed refuses.
        let fresh = cursor(&path, &path_identity(&path).unwrap());
        let wrong_checkpoint =
            fresh.replace(&identity.path_hash, &"0".repeat(identity.path_hash.len()));
        assert!(project_at(&path, &wrong_checkpoint, &exact).is_none());
        for malformed in [
            String::new(),
            "v2:1:1:1:bad".to_owned(),
            fresh.replace(":k2:", ":not-kiro:"),
            fresh.replacen("v2:", "v1:", 1),
        ] {
            assert!(
                project_at(&path, &malformed, &exact).is_none(),
                "accepted malformed cursor {malformed}"
            );
        }
        // A zero budget or oversized committed prefix cannot be scanned.
        let mut file = File::open(&path).unwrap();
        let mut zero = 0;
        assert!(
            project(LabelRead {
                path: &path,
                file: &mut file,
                cursor: &fresh,
                owners: &exact,
                byte_budget: &mut zero,
            })
            .is_none()
        );
    }

    #[test]
    fn public_read_surfaces_no_label_for_missing_metadata_or_replacement() {
        let scratch = Scratch::new();
        // Missing metadata: a minimal supported user row yields no label.
        let path = write(
            &scratch.0,
            "sess_minimal/messages.jsonl",
            "{\"id\":\"u1\",\"timestamp\":\"2026-11-20T12:00:00Z\",\"payload\":{\"type\":\"user\"}}\n",
        );
        let identity = path_identity(&path).unwrap();
        let cursor = cursor(&path, &identity);
        let exact = owners(&[("sess_minimal", None)]);
        assert!(
            public_read(&path, &cursor, &exact)
                .values()
                .all(|label: &SessionLabel| label.title.is_none() && label.workspace.is_none())
        );
        // Wrong owner still produces no label and no unrelated source entry.
        let wrong = owners(&[("sess_minimal", Some("other-worker"))]);
        assert!(public_read(&path, &cursor, &wrong).is_empty());
        // Replacing the source after collection withholds any projection.
        fs::remove_file(&path).unwrap();
        fs::write(&path, "{\"id\":\"u2\",\"timestamp\":\"2026-11-20T12:00:01Z\",\"payload\":{\"type\":\"user\"}}\n").unwrap();
        assert!(public_read(&path, &cursor, &exact).is_empty());
    }
}
