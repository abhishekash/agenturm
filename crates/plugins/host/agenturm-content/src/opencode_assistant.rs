//! OpenCode implementation of the optional assistant-text provider contract.
//!
//! Proof stays in the OpenCode harness; this adapter maps one exact retained
//! reply selection to the provider trait, applies cancellation, and returns an
//! opaque source binding that rechecks the native database/WAL fingerprint at
//! disclosure. Registered-provider wiring and grants live outside this module.

use crate::assistant_text::{
    AssistantReplyBounds, AssistantReplyFinality, AssistantReplySelection, AssistantTextProvider,
    ProvenAssistantReply, ProvenAssistantReplyExcerpt, ProvenAssistantReplyWithBounds,
};
use agenturm_opencode_harness::{
    AssistantTextEvidence, PromptSourceStamp, prove_assistant_replies,
};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// Optional OpenCode assistant-text capability. OpenCode attributes replies
/// only to sessions, never to a per-message worker id; delegated workers are
/// separate sessions selected directly.
pub struct OpenCodeAssistantText;

const SOURCE_CHANGED: &str =
    "OpenCode assistant reply source changed or no longer matches the committed checkpoint";
const UNAVAILABLE: &str = "The selected assistant reply has no provable visible final text";
const BINDING_PREFIX: &str = "oc-asst-v1:";

fn check_cancel(cancel: Option<&AtomicBool>) -> Result<(), String> {
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return Err("Assistant reply read cancelled".into());
    }
    Ok(())
}

fn valid_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

impl OpenCodeAssistantText {
    fn prove_reply_excerpt_inner(
        &self,
        source_path: &Path,
        selection: &AssistantReplySelection<'_>,
        cancel: Option<&AtomicBool>,
    ) -> Result<ProvenAssistantReplyExcerpt, String> {
        check_cancel(cancel)?;
        if selection.session_id.is_empty()
            || selection.session_id.len() > 256
            || selection.session_id.chars().any(char::is_control)
            || selection.event_id.is_empty()
            || selection.event_id.len() > 256
            || selection.turn_id.is_empty()
            || selection.turn_id.len() > 200
        {
            return Err("Invalid assistant reply selection".into());
        }
        if selection.worker_id.is_some() {
            return Err(
                "OpenCode assistant replies are not attributed to workers; select the delegated session directly"
                    .into(),
            );
        }
        let evidence = [AssistantTextEvidence {
            event_id: selection.event_id,
            turn_id: selection.turn_id,
            revision: selection.revision,
            observed_at_unix_ns: selection.observed_at_unix_ns,
            admitted_proof: selection.admitted_cursor,
        }];
        let mut proven = prove_assistant_replies(
            source_path,
            selection.cursor,
            selection.session_id,
            &evidence,
        )
        .map_err(|error| {
            let message = error.to_string();
            if message == SOURCE_CHANGED {
                message
            } else {
                format!("The selected assistant reply is unavailable: {message}")
            }
        })?;
        check_cancel(cancel)?;
        let reply = proven
            .replies
            .remove(selection.event_id)
            .ok_or_else(|| UNAVAILABLE.to_owned())?;
        if reply.event_id != selection.event_id
            || reply.turn_id != selection.turn_id
            || reply.observed_at_unix_ns != selection.observed_at_unix_ns
        {
            return Err(UNAVAILABLE.into());
        }
        let finality = if reply.complete {
            AssistantReplyFinality::Complete
        } else {
            AssistantReplyFinality::Latest
        };
        let full_bytes = reply
            .full_bytes
            .max(reply.text.len())
            .max(reply.ending.as_ref().map_or(0, String::len));
        let ending = reply
            .truncated
            .then_some(reply.ending)
            .flatten()
            .filter(|ending| !ending.is_empty());
        Ok(ProvenAssistantReplyExcerpt {
            reply: ProvenAssistantReply {
                text: reply.text,
                event_id: reply.event_id,
                turn_id: reply.turn_id,
                revision: selection.revision,
                observed_at_unix_ns: reply.observed_at_unix_ns,
                finality,
                source_binding: format!(
                    "{BINDING_PREFIX}{}|{}",
                    reply.admitted_proof,
                    proven.stamp.binding()
                ),
            },
            bounds: AssistantReplyBounds {
                truncated: reply.truncated,
                full_bytes,
                provider_limit_bytes: Some(reply.text_limit_bytes),
            },
            ending,
        })
    }
}

impl AssistantTextProvider for OpenCodeAssistantText {
    fn prove_reply(
        &self,
        source_path: &Path,
        selection: &AssistantReplySelection<'_>,
        cancel: Option<&AtomicBool>,
    ) -> Result<ProvenAssistantReply, String> {
        self.prove_reply_excerpt_inner(source_path, selection, cancel)
            .map(|proven| proven.reply)
    }

    fn prove_reply_with_bounds(
        &self,
        source_path: &Path,
        selection: &AssistantReplySelection<'_>,
        cancel: Option<&AtomicBool>,
    ) -> Result<ProvenAssistantReplyWithBounds, String> {
        self.prove_reply_excerpt_inner(source_path, selection, cancel)
            .map(|proven| ProvenAssistantReplyWithBounds {
                reply: proven.reply,
                bounds: proven.bounds,
            })
    }

    fn prove_reply_excerpt(
        &self,
        source_path: &Path,
        selection: &AssistantReplySelection<'_>,
        cancel: Option<&AtomicBool>,
    ) -> Result<ProvenAssistantReplyExcerpt, String> {
        self.prove_reply_excerpt_inner(source_path, selection, cancel)
    }

    fn verify_source(&self, source_path: &Path, source_binding: &str) -> Result<(), String> {
        let Some(rest) = source_binding.strip_prefix(BINDING_PREFIX) else {
            return Err("Invalid assistant reply source binding".into());
        };
        let Some((proof, stamp_binding)) = rest.split_once('|') else {
            return Err("Invalid assistant reply source binding".into());
        };
        let Some(digest) = proof.strip_prefix("oc7:") else {
            return Err("Invalid assistant reply source binding".into());
        };
        if !valid_sha256_hex(digest) {
            return Err("Invalid assistant reply source binding".into());
        }
        PromptSourceStamp::verify_binding(source_path, stamp_binding)
            .map_err(|_| SOURCE_CHANGED.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_opencode_harness::poll;
    use rusqlite::{Connection, params};
    use serde_json::Value;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    const FIXTURE: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../test-support/fixtures/native_review/opencode-2.2.5.assistant.synthetic.json"
    ));

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(label: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "agenturm-content-assistant-{label}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }

        fn path(&self) -> PathBuf {
            self.0.join("opencode.db")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn fixture_db_at(path: &Path) {
        let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
        let db = Connection::open(path).unwrap();
        for statement in fixture["schema"].as_array().unwrap() {
            db.execute_batch(statement.as_str().unwrap()).unwrap();
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        for (index, row) in fixture["rows"]["session_v2"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
        {
            db.execute(
                "INSERT INTO session_v2
                 (id,project_id,slug,directory,title,version,agent,model,time_created,
                  time_updated,time_busy,time_idle,idle_outcome,parent_id,fork_session_id)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
                params![
                    row["id"].as_str().unwrap(),
                    row["project_id"].as_str().unwrap(),
                    row["slug"].as_str().unwrap(),
                    row["directory"].as_str().unwrap(),
                    row["title"].as_str(),
                    row["version"].as_str().unwrap(),
                    row["agent"].as_str(),
                    row["model"].as_object().map(|_| row["model"].to_string()),
                    row["time_created"].as_i64().unwrap(),
                    now - index as i64,
                    row["time_busy"].as_i64(),
                    row["time_idle"].as_i64(),
                    row["idle_outcome"].as_str(),
                    row["parent_id"].as_str(),
                    row["fork_session_id"].as_str(),
                ],
            )
            .unwrap();
        }
        for row in fixture["rows"]["session_message"].as_array().unwrap() {
            db.execute(
                "INSERT INTO session_message
                 (id,session_id,type,seq,time_created,time_updated,data)
                 VALUES (?1,?2,?3,?4,?5,?6,?7)",
                params![
                    row["id"].as_str().unwrap(),
                    row["session_id"].as_str().unwrap(),
                    row["type"].as_str().unwrap(),
                    row["seq"].as_i64().unwrap(),
                    row["time_created"].as_i64().unwrap(),
                    row["time_updated"].as_i64().unwrap(),
                    row["data"].to_string(),
                ],
            )
            .unwrap();
        }
        for row in fixture["rows"]["session_part"].as_array().unwrap() {
            db.execute(
                "INSERT INTO session_part
                 (message_id,session_id,ordinal,type,call_id,time_created,time_updated,data)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                params![
                    row["message_id"].as_str().unwrap(),
                    row["session_id"].as_str().unwrap(),
                    row["ordinal"].as_i64().unwrap(),
                    row["type"].as_str().unwrap(),
                    row["call_id"].as_str(),
                    row["time_created"].as_i64().unwrap(),
                    row["time_updated"].as_i64().unwrap(),
                    row["data"].to_string(),
                ],
            )
            .unwrap();
        }
    }

    fn fixture_db(label: &str) -> (Scratch, PathBuf) {
        let scratch = Scratch::new(label);
        let path = scratch.path();
        fixture_db_at(&path);
        (scratch, path)
    }

    fn collect_observations(path: &Path) -> (String, Vec<Value>) {
        let mut cursor = String::new();
        let mut records = Vec::new();
        for _ in 0..64 {
            let batch = poll(path, "harness.opencode", &cursor, 256, 1024 * 1024).unwrap();
            cursor = batch["cursor"].as_str().unwrap().to_owned();
            let page = batch["records"].as_array().unwrap();
            records.extend(page.iter().cloned());
            if page.is_empty() && batch["backfill"]["state"].as_str() != Some("running") {
                break;
            }
        }
        (cursor, records)
    }

    #[derive(Clone, Debug)]
    struct Obs {
        event_id: String,
        turn_id: String,
        revision: u32,
        time_ns: u64,
    }

    fn assistant_observations(records: &[Value], session: &str) -> Vec<Obs> {
        let mut observations = Vec::new();
        for record in records {
            if record["kind"] != "message"
                || record["payload"]["role"] != "assistant"
                || record["identity"]["session_id"].as_str() != Some(session)
            {
                continue;
            }
            let Some(event_id) = record["event_id"].as_str() else {
                continue;
            };
            let Some(turn_id) = record["identity"]["turn_id"].as_str() else {
                continue;
            };
            observations.push(Obs {
                event_id: event_id.to_owned(),
                turn_id: turn_id.to_owned(),
                revision: record["revision"].as_u64().unwrap() as u32,
                time_ns: record["time_ns"].as_str().unwrap().parse().unwrap(),
            });
        }
        observations.sort_by_key(|row| (row.time_ns, row.event_id.clone()));
        observations
    }

    fn selection<'a>(
        session: &'a str,
        cursor: &'a str,
        observation: &'a Obs,
    ) -> AssistantReplySelection<'a> {
        AssistantReplySelection {
            session_id: session,
            worker_id: None,
            event_id: &observation.event_id,
            turn_id: &observation.turn_id,
            revision: observation.revision,
            observed_at_unix_ns: observation.time_ns,
            cursor,
            admitted_cursor: None,
        }
    }

    #[test]
    fn proves_visible_reply_returns_finality_and_rechecks_source_binding() {
        let (_scratch, path) = fixture_db("provider");
        let (cursor, records) = collect_observations(&path);
        let provider = OpenCodeAssistantText;
        let primary = assistant_observations(&records, "ses_assistant_fixture");
        assert_eq!(primary.len(), 2);
        let progress = &primary[0];
        let reply = &primary[1];

        let proved = provider
            .prove_reply(
                &path,
                &selection("ses_assistant_fixture", &cursor, reply),
                None,
            )
            .unwrap();
        assert_eq!(proved.text, "First visible part.\n\nSecond visible part.");
        assert_eq!(proved.event_id, reply.event_id);
        assert_eq!(proved.turn_id, reply.turn_id);
        assert_eq!(proved.revision, reply.revision);
        assert_eq!(proved.observed_at_unix_ns, reply.time_ns);
        assert_eq!(proved.finality, AssistantReplyFinality::Complete);
        assert!(proved.source_binding.starts_with("oc-asst-v1:oc7:"));
        provider
            .verify_source(&path, &proved.source_binding)
            .unwrap();

        // Intermediate progress, tool-only and reasoning-only steps refuse.
        let tool_only = assistant_observations(&records, "ses_tool_only");
        let reasoning_only = assistant_observations(&records, "ses_reasoning_only");
        for (session, observation) in [
            ("ses_assistant_fixture", progress),
            ("ses_tool_only", &tool_only[0]),
            ("ses_reasoning_only", &reasoning_only[0]),
        ] {
            assert!(
                provider
                    .prove_reply(&path, &selection(session, &cursor, observation), None)
                    .is_err(),
                "{session}"
            );
        }

        // An incomplete turn is labelled Latest.
        let pending = &assistant_observations(&records, "ses_pending")[0];
        let latest = provider
            .prove_reply(&path, &selection("ses_pending", &cursor, pending), None)
            .unwrap();
        assert_eq!(latest.text, "Unfinished latest answer.");
        assert_eq!(latest.finality, AssistantReplyFinality::Latest);

        // Delegated workers are separate sessions and are never attributed to a worker id.
        let worker = &assistant_observations(&records, "ses_worker_fixture")[0];
        let worker_reply = provider
            .prove_reply(
                &path,
                &selection("ses_worker_fixture", &cursor, worker),
                None,
            )
            .unwrap();
        assert_eq!(worker_reply.text, "Worker visible answer.");
        assert!(
            provider
                .prove_reply(
                    &path,
                    &selection("ses_assistant_fixture", &cursor, worker),
                    None
                )
                .is_err()
        );
        let mut bad_worker = selection("ses_worker_fixture", &cursor, worker);
        bad_worker.worker_id = Some("worker-1");
        assert!(provider.prove_reply(&path, &bad_worker, None).is_err());

        // Wrong identity coordinates and cancelled reads refuse.
        let mut wrong = selection("ses_assistant_fixture", &cursor, reply);
        wrong.observed_at_unix_ns += 1;
        assert!(provider.prove_reply(&path, &wrong, None).is_err());
        let zero_turn = format!("oc:{}", "0".repeat(64));
        let mut wrong = selection("ses_assistant_fixture", &cursor, reply);
        wrong.turn_id = &zero_turn;
        assert!(provider.prove_reply(&path, &wrong, None).is_err());
        let cancelled = AtomicBool::new(true);
        assert!(
            provider
                .prove_reply(
                    &path,
                    &selection("ses_assistant_fixture", &cursor, reply),
                    Some(&cancelled)
                )
                .is_err()
        );

        // Replacing the source invalidates the opaque binding.
        let replacement = path.with_file_name("provider-replacement.db");
        fixture_db_at(&replacement);
        fs::rename(&replacement, &path).unwrap();
        assert!(
            provider
                .verify_source(&path, &proved.source_binding)
                .is_err()
        );
        assert!(provider.verify_source(&path, "invalid-binding").is_err());
        assert!(
            provider
                .prove_reply(
                    &path,
                    &selection("ses_assistant_fixture", &cursor, reply),
                    None
                )
                .is_err()
        );
    }

    #[test]
    fn provider_bounds_reported_9_9_kb_and_18_9_kb_replies() {
        let marker = "PROVIDER_TAIL_MARKER";
        for (label, len, expect_truncated) in [
            ("provider-9-9kb", 10_137usize, false),
            ("provider-18-9kb", 19_353usize, true),
        ] {
            let scratch = Scratch::new(label);
            let path = scratch.path();
            fixture_db_at(&path);
            let marker_text = format!("{marker}_{len}");
            let text = format!("{}{marker_text}", "d".repeat(len - marker_text.len()));
            assert_eq!(text.len(), len);
            let db = Connection::open(&path).unwrap();
            db.execute(
                "UPDATE session_part SET data=?1 WHERE message_id='msg_reply' AND ordinal=1",
                [serde_json::json!({"type":"text","text":text}).to_string()],
            )
            .unwrap();
            db.execute(
                "UPDATE session_part SET data=?1 WHERE message_id='msg_reply' AND ordinal=3",
                [serde_json::json!({"type":"text","text":""}).to_string()],
            )
            .unwrap();
            drop(db);
            let (cursor, records) = collect_observations(&path);
            let reply = &assistant_observations(&records, "ses_assistant_fixture")[1];
            let proved = OpenCodeAssistantText
                .prove_reply_excerpt(
                    &path,
                    &selection("ses_assistant_fixture", &cursor, reply),
                    None,
                )
                .unwrap();
            assert_eq!(proved.bounds.truncated, expect_truncated, "{label}");
            assert_eq!(proved.bounds.full_bytes, len, "{label}");
            assert_eq!(proved.bounds.provider_limit_bytes, Some(16 * 1024));
            if expect_truncated {
                assert_eq!(proved.reply.text.len(), 16 * 1024);
                assert!(text.starts_with(&proved.reply.text));
                assert!(!proved.reply.text.contains(marker));
                let ending = proved.ending.as_ref().expect("verified ending");
                assert!(ending.contains(&marker_text), "{label}");
                assert!(text.ends_with(ending));
                assert!(!ending.contains('\u{FFFD}'));
            } else {
                assert_eq!(proved.reply.text, text);
                assert!(proved.ending.is_none());
            }
            assert!(!proved.reply.text.contains('\u{FFFD}'));
            OpenCodeAssistantText
                .verify_source(&path, &proved.reply.source_binding)
                .unwrap();
        }
    }

    #[test]
    fn source_binding_rechecks_main_and_wal_fingerprint() {
        let (_scratch, path) = fixture_db("wal");
        let holder = Connection::open(&path).unwrap();
        holder
            .execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
                 CREATE TABLE wal_marker(value INTEGER);
                 INSERT INTO wal_marker VALUES (1);",
            )
            .unwrap();
        assert!(path.with_file_name("opencode.db-wal").exists());
        assert!(path.with_file_name("opencode.db-shm").exists());
        let (cursor, records) = collect_observations(&path);
        let provider = OpenCodeAssistantText;
        let reply = &assistant_observations(&records, "ses_assistant_fixture")[1];
        let proved = provider
            .prove_reply(
                &path,
                &selection("ses_assistant_fixture", &cursor, reply),
                None,
            )
            .unwrap();
        provider
            .verify_source(&path, &proved.source_binding)
            .unwrap();
        holder
            .execute("INSERT INTO wal_marker VALUES (2)", [])
            .unwrap();
        assert!(holder.is_autocommit(), "statement committed to the WAL");
        assert!(path.with_file_name("opencode.db-wal").exists());
        assert!(
            provider
                .verify_source(&path, &proved.source_binding)
                .is_err()
        );
    }
}
