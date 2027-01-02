//! Synthetic native proof tests for visible OpenCode assistant replies.

use super::*;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const FIXTURE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../test-support/fixtures/native_review/opencode-2.2.5.assistant.synthetic.json"
));
const SECRET: &str = "ASSISTANT_FIXTURE_SECRET";
const HARNESS_TEXT_LIMIT: usize = 16 * 1024;
const SOURCE_CHANGED: &str =
    "OpenCode assistant reply source changed or no longer matches the committed checkpoint";

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "agenturm-opencode-assistant-{label}-{}-{}",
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

fn fixture_json() -> Value {
    serde_json::from_str(FIXTURE).unwrap()
}

fn fixture_schema(db: &Connection, with_native_part: bool) {
    for statement in fixture_json()["schema"].as_array().unwrap() {
        db.execute_batch(statement.as_str().unwrap()).unwrap();
    }
    if with_native_part {
        db.execute_batch(
            "CREATE TABLE part(
                id TEXT PRIMARY KEY,
                message_id TEXT NOT NULL,
                session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL,
                data TEXT NOT NULL
            );",
        )
        .unwrap();
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn fixture_db_at(path: &Path) {
    let fixture = fixture_json();
    let db = Connection::open(path).unwrap();
    fixture_schema(&db, false);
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
                now_ms() - index as i64,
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
        let state = batch["backfill"]["state"].as_str().unwrap_or("");
        if page.is_empty() && state != "running" {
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

fn prove_one(
    path: &Path,
    cursor: &str,
    session: &str,
    observation: &Obs,
    admitted_proof: Option<&str>,
) -> Result<ProvenAssistantReplies> {
    prove_assistant_replies(
        path,
        cursor,
        session,
        &[AssistantTextEvidence {
            event_id: &observation.event_id,
            turn_id: &observation.turn_id,
            revision: observation.revision,
            observed_at_unix_ns: observation.time_ns,
            admitted_proof,
        }],
    )
}

fn insert_session(db: &Connection, id: &str, parent: Option<&str>) {
    db.execute(
        "INSERT INTO session_v2
         (id,project_id,slug,directory,title,version,agent,model,time_created,time_updated,
          time_busy,time_idle,idle_outcome,parent_id,fork_session_id)
         VALUES (?1,'fixture','fixture','/fixture','fixture','2.2.5','build','{}',?2,?2,
                 NULL,?3,?4,?5,NULL)",
        params![
            id,
            now_ms() - 100,
            now_ms(),
            if parent.is_some() { "succeeded" } else { "" },
            parent
        ],
    )
    .unwrap();
}

fn insert_message(
    db: &Connection,
    id: &str,
    session: &str,
    kind: &str,
    seq: i64,
    updated: i64,
    data: &Value,
) {
    db.execute(
        "INSERT INTO session_message
         (id,session_id,type,seq,time_created,time_updated,data)
         VALUES (?1,?2,?3,?4,?5,?5,?6)",
        params![id, session, kind, seq, updated, data.to_string()],
    )
    .unwrap();
}

fn insert_part(
    db: &Connection,
    message: &str,
    session: &str,
    ordinal: i64,
    kind: &str,
    updated: i64,
    data: &Value,
) {
    db.execute(
        "INSERT INTO session_part
         (message_id,session_id,ordinal,type,call_id,time_created,time_updated,data)
         VALUES (?1,?2,?3,?4,NULL,?5,?5,?6)",
        params![message, session, ordinal, kind, updated, data.to_string()],
    )
    .unwrap();
}

fn standalone_db(label: &str, with_native_part: bool) -> (Scratch, PathBuf, Connection) {
    let scratch = Scratch::new(label);
    let path = scratch.path();
    let db = Connection::open(&path).unwrap();
    fixture_schema(&db, with_native_part);
    (scratch, path, db)
}

#[test]
fn proves_visible_final_answer_and_excludes_hidden_parts_and_intermediate_progress() {
    let (_scratch, path) = fixture_db("primary");
    let (cursor, records) = collect_observations(&path);
    let observations = assistant_observations(&records, "ses_assistant_fixture");
    assert_eq!(observations.len(), 2, "progress and reply steps");
    let progress = &observations[0];
    let reply = &observations[1];

    let proven = prove_one(&path, &cursor, "ses_assistant_fixture", reply, None).unwrap();
    let proved = proven.replies.get(&reply.event_id).unwrap();
    assert_eq!(proved.text, "First visible part.\n\nSecond visible part.");
    assert_eq!(proved.turn_id, reply.turn_id);
    assert_eq!(proved.observed_at_unix_ns, reply.time_ns);
    assert!(proved.final_step);
    assert!(proved.complete);
    assert!(!proved.truncated);
    assert_eq!(proved.full_bytes, proved.text.len());
    assert_eq!(proved.text_limit_bytes, HARNESS_TEXT_LIMIT);
    assert!(proved.admitted_proof.starts_with("oc7:"));
    assert_eq!(proved.admitted_proof.len(), 4 + 64);
    assert!(!proved.text.contains(SECRET));
    assert!(!proved.admitted_proof.contains(SECRET));

    // An intermediate assistant step in the same turn is never disclosed.
    let progress = prove_one(&path, &cursor, "ses_assistant_fixture", progress, None).unwrap();
    assert!(progress.replies.is_empty());
}

#[test]
fn tool_only_reasoning_only_and_pending_latest_controls() {
    let (_scratch, path) = fixture_db("controls");
    let (cursor, records) = collect_observations(&path);

    for session in ["ses_tool_only", "ses_reasoning_only"] {
        let observations = assistant_observations(&records, session);
        assert_eq!(observations.len(), 1, "{session}");
        let proven = prove_one(&path, &cursor, session, &observations[0], None).unwrap();
        assert!(
            proven.replies.is_empty(),
            "{session} must not disclose hidden content"
        );
    }

    let pending = assistant_observations(&records, "ses_pending");
    assert_eq!(pending.len(), 1);
    let proven = prove_one(&path, &cursor, "ses_pending", &pending[0], None).unwrap();
    let proved = proven.replies.get(&pending[0].event_id).unwrap();
    assert_eq!(proved.text, "Unfinished latest answer.");
    assert!(proved.final_step);
    assert!(
        !proved.complete,
        "no following idle boundary means finality is latest"
    );
}

#[test]
fn delegated_worker_session_is_isolated_from_parent_and_siblings() {
    let (_scratch, path) = fixture_db("delegation");
    let (cursor, records) = collect_observations(&path);
    let parent = assistant_observations(&records, "ses_assistant_fixture");
    let worker = assistant_observations(&records, "ses_worker_fixture");
    assert_eq!(parent.len(), 2);
    assert_eq!(worker.len(), 1);

    let proven = prove_one(&path, &cursor, "ses_worker_fixture", &worker[0], None).unwrap();
    assert_eq!(
        proven.replies.get(&worker[0].event_id).unwrap().text,
        "Worker visible answer."
    );

    // The same worker event cannot be proved under the parent session.
    let cross_parent =
        prove_one(&path, &cursor, "ses_assistant_fixture", &worker[0], None).unwrap();
    assert!(cross_parent.replies.is_empty());
    // A parent reply cannot be proved under the delegated child session.
    let cross_child = prove_one(&path, &cursor, "ses_worker_fixture", &parent[1], None).unwrap();
    assert!(cross_child.replies.is_empty());
}

#[test]
fn mismatched_identity_proof_or_source_never_discloses() {
    let (_scratch, path) = fixture_db("negative");
    let (cursor, records) = collect_observations(&path);
    let observations = assistant_observations(&records, "ses_assistant_fixture");
    let reply = &observations[1];

    let mut wrong_turn = reply.clone();
    wrong_turn.turn_id = format!("oc:{}", "0".repeat(64));
    assert!(
        prove_one(&path, &cursor, "ses_assistant_fixture", &wrong_turn, None)
            .unwrap()
            .replies
            .is_empty()
    );

    let mut wrong_time = reply.clone();
    wrong_time.time_ns += 1;
    assert!(
        prove_one(&path, &cursor, "ses_assistant_fixture", &wrong_time, None)
            .unwrap()
            .replies
            .is_empty()
    );

    let mut wrong_event = reply.clone();
    wrong_event.event_id = format!("oc:{}", "f".repeat(64));
    assert!(
        prove_one(&path, &cursor, "ses_assistant_fixture", &wrong_event, None)
            .unwrap()
            .replies
            .is_empty()
    );

    let mut future_revision = reply.clone();
    future_revision.revision = u32::MAX;
    assert!(
        prove_one(
            &path,
            &cursor,
            "ses_assistant_fixture",
            &future_revision,
            None
        )
        .unwrap()
        .replies
        .is_empty()
    );

    let bad_proof = format!("oc7:{}", "0".repeat(64));
    assert!(
        prove_one(
            &path,
            &cursor,
            "ses_assistant_fixture",
            reply,
            Some(&bad_proof)
        )
        .unwrap()
        .replies
        .is_empty()
    );
    assert!(
        prove_one(
            &path,
            &cursor,
            "ses_assistant_fixture",
            reply,
            Some("not-an-oc7-proof")
        )
        .unwrap()
        .replies
        .is_empty()
    );

    // Duplicate evidence for one identity is ambiguous and rejected.
    let duplicate = prove_assistant_replies(
        &path,
        &cursor,
        "ses_assistant_fixture",
        &[
            AssistantTextEvidence {
                event_id: &reply.event_id,
                turn_id: &reply.turn_id,
                revision: reply.revision,
                observed_at_unix_ns: reply.time_ns,
                admitted_proof: None,
            },
            AssistantTextEvidence {
                event_id: &reply.event_id,
                turn_id: &reply.turn_id,
                revision: reply.revision,
                observed_at_unix_ns: reply.time_ns,
                admitted_proof: None,
            },
        ],
    );
    assert!(duplicate.is_err());

    // A valid admission digest survives unrelated writes.
    let proven = prove_one(&path, &cursor, "ses_assistant_fixture", reply, None).unwrap();
    let proof = proven
        .replies
        .get(&reply.event_id)
        .unwrap()
        .admitted_proof
        .clone();
    Connection::open(&path)
        .unwrap()
        .execute(
            "INSERT INTO session_message
             (id,session_id,type,seq,time_created,time_updated,data)
             VALUES ('msg_unrelated','ses_assistant_fixture','user',50,1794650500050,1794650500050,'{\"text\":\"unrelated\"}')",
            [],
        )
        .unwrap();
    let after_write =
        prove_one(&path, &cursor, "ses_assistant_fixture", reply, Some(&proof)).unwrap();
    assert_eq!(
        after_write.replies.get(&reply.event_id).unwrap().text,
        "First visible part.\n\nSecond visible part."
    );

    // In-place visible text rewrite invalidates the exact admission digest.
    Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE session_part SET data=?1 WHERE message_id='msg_reply' AND ordinal=1",
            [json!({"type":"text","text":"Rewritten reply."}).to_string()],
        )
        .unwrap();
    let rewritten =
        prove_one(&path, &cursor, "ses_assistant_fixture", reply, Some(&proof)).unwrap();
    assert!(rewritten.replies.is_empty());

    // Replacing the source database changes its epoch and fails closed.
    let replacement = path.with_file_name("replacement.db");
    fixture_db_at(&replacement);
    fs::rename(&replacement, &path).unwrap();
    let replaced = prove_assistant_replies(
        &path,
        &cursor,
        "ses_assistant_fixture",
        &[AssistantTextEvidence {
            event_id: &reply.event_id,
            turn_id: &reply.turn_id,
            revision: reply.revision,
            observed_at_unix_ns: reply.time_ns,
            admitted_proof: None,
        }],
    );
    assert!(replaced.is_err());
    assert_eq!(replaced.err().unwrap().to_string(), SOURCE_CHANGED);
}

#[test]
fn bounded_sizes_malformed_parts_and_unsupported_schema_fail_closed() {
    // Malformed visible part JSON.
    let (_scratch, path) = fixture_db("malformed");
    let (cursor, records) = collect_observations(&path);
    let reply = assistant_observations(&records, "ses_assistant_fixture")[1].clone();
    Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE session_part SET data='{not-json' WHERE message_id='msg_reply' AND ordinal=1",
            [],
        )
        .unwrap();
    assert!(prove_one(&path, &cursor, "ses_assistant_fixture", &reply, None).is_err());

    // Visible text above the returned excerpt bound is still proved as a
    // bounded prefix with explicit truncation metadata rather than omitted.
    let oversized = "x".repeat(17 * 1024);
    let (_scratch, path, cursor, reply) = standalone_reply("above-excerpt-bound", &[&oversized]);
    let proven = prove_one(&path, &cursor, "ses_long", &reply, None).unwrap();
    let proved = proven.replies.get(&reply.event_id).unwrap();
    assert!(proved.truncated);
    assert_eq!(proved.full_bytes, oversized.len());
    assert_eq!(proved.text.len(), HARNESS_TEXT_LIMIT);
    assert_eq!(proved.text_limit_bytes, HARNESS_TEXT_LIMIT);
    assert_eq!(proved.text, "x".repeat(HARNESS_TEXT_LIMIT));
    assert_eq!(
        proved.ending.as_deref(),
        Some("x".repeat(HARNESS_TEXT_LIMIT).as_str())
    );

    // Oversized raw part row exceeds the per-row/proof bound with an explicit
    // specific limit rather than disappearing.
    let (_scratch, path) = fixture_db("oversized-row");
    let (cursor, records) = collect_observations(&path);
    let reply = assistant_observations(&records, "ses_assistant_fixture")[1].clone();
    Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE session_part SET data=?1 WHERE message_id='msg_reply' AND ordinal=1",
            [json!({"type":"text","text":"y".repeat(270 * 1024)}).to_string()],
        )
        .unwrap();
    let error = prove_one(&path, &cursor, "ses_assistant_fixture", &reply, None)
        .err()
        .unwrap();
    assert!(error.to_string().contains("oversized"));
    assert!(error.to_string().contains("256 KiB proof limit"));

    // An older layout with no current session tables is explicitly unsupported.
    let scratch = Scratch::new("unsupported");
    let old_path = scratch.path();
    let old = Connection::open(&old_path).unwrap();
    old.execute_batch(
        "CREATE TABLE session(id TEXT); CREATE TABLE message(id TEXT); CREATE TABLE part(id TEXT);",
    )
    .unwrap();
    let (epoch, signature) = fingerprint(&old_path).unwrap();
    let old_cursor = format!(
        "oc3:{epoch}:{signature}:{}:0:m:0:0:0:0:0:0:0",
        "a".repeat(64)
    );
    let error = prove_assistant_replies(
        &old_path,
        &old_cursor,
        "ses_old",
        &[AssistantTextEvidence {
            event_id: "oc:old",
            turn_id: "oc:turn",
            revision: 1,
            observed_at_unix_ns: 1,
            admitted_proof: None,
        }],
    )
    .err()
    .unwrap();
    assert!(error.to_string().contains("unsupported OpenCode schema"));
}

#[test]
fn legacy_inline_content_part_table_and_shadowing_are_bounded() {
    // Inline legacy content blocks are read only when no native part row exists.
    let (_scratch, path, db) = standalone_db("legacy-inline", false);
    insert_session(&db, "ses_inline", None);
    insert_message(
        &db,
        "msg_inline_user",
        "ses_inline",
        "user",
        10,
        1_794_650_501_000,
        &json!({"text": "Inline request"}),
    );
    insert_message(
        &db,
        "msg_inline_reply",
        "ses_inline",
        "assistant",
        20,
        1_794_650_501_020,
        &json!({"finish":"stop","content":[
            {"type":"reasoning","text":"ASSISTANT_FIXTURE_SECRET-inline-reasoning"},
            {"type":"text","text":"Inline visible."},
            {"type":"tool","name":"shell","state":{"status":"completed","input":{"command":"pytest"},"metadata":{"exit":0}}},
            {"type":"text","text":"ASSISTANT_FIXTURE_SECRET-synthetic","synthetic":true},
            {"type":"text","text":"Second inline."}
        ]}),
    );
    insert_message(
        &db,
        "msg_inline_idle",
        "ses_inline",
        "idle",
        30,
        1_794_650_501_030,
        &json!({"outcome":"succeeded"}),
    );
    let (cursor, records) = collect_observations(&path);
    let inline = assistant_observations(&records, "ses_inline");
    assert_eq!(inline.len(), 1);
    let proven = prove_one(&path, &cursor, "ses_inline", &inline[0], None).unwrap();
    let reply = proven.replies.get(&inline[0].event_id).unwrap();
    assert_eq!(reply.text, "Inline visible.\n\nSecond inline.");
    assert!(reply.complete);

    // A hidden-only session_part row shadows legacy inline content.
    insert_session(&db, "ses_shadow", None);
    insert_message(
        &db,
        "msg_shadow_user",
        "ses_shadow",
        "user",
        10,
        1_794_650_501_040,
        &json!({"text": "Shadow request"}),
    );
    insert_message(
        &db,
        "msg_shadow_reply",
        "ses_shadow",
        "assistant",
        20,
        1_794_650_501_050,
        &json!({"finish":"stop","content":[{"type":"text","text":"ASSISTANT_FIXTURE_SECRET-shadow-inline"}]}),
    );
    insert_part(
        &db,
        "msg_shadow_reply",
        "ses_shadow",
        0,
        "reasoning",
        1_794_650_501_050,
        &json!({"type":"reasoning","text":"ASSISTANT_FIXTURE_SECRET-shadow-reasoning"}),
    );
    insert_message(
        &db,
        "msg_shadow_idle",
        "ses_shadow",
        "idle",
        30,
        1_794_650_501_060,
        &json!({"outcome":"succeeded"}),
    );
    let (cursor, records) = collect_observations(&path);
    let shadow = assistant_observations(&records, "ses_shadow");
    assert_eq!(shadow.len(), 1);
    assert!(
        prove_one(&path, &cursor, "ses_shadow", &shadow[0], None)
            .unwrap()
            .replies
            .is_empty()
    );

    // The optional native part table is a compatible legacy text source.
    let (_scratch, path, db) = standalone_db("native-part-table", true);
    insert_session(&db, "ses_part_table", None);
    insert_message(
        &db,
        "msg_part_table_user",
        "ses_part_table",
        "user",
        10,
        1_794_650_501_070,
        &json!({"text": "Part table request"}),
    );
    insert_message(
        &db,
        "msg_part_table_reply",
        "ses_part_table",
        "assistant",
        20,
        1_794_650_501_080,
        &json!({"finish":"stop","content":[]}),
    );
    db.execute(
        "INSERT INTO part(id,message_id,session_id,time_created,time_updated,data)
         VALUES ('prt_0','msg_part_table_reply','ses_part_table',?1,?1,?2)",
        params![
            1_794_650_501_080i64,
            json!({"type":"text","text":"First part-table text."}).to_string()
        ],
    )
    .unwrap();
    db.execute(
        "INSERT INTO part(id,message_id,session_id,time_created,time_updated,data)
         VALUES ('prt_1','msg_part_table_reply','ses_part_table',?1,?1,?2)",
        params![
            1_794_650_501_080i64,
            json!({"type":"reasoning","text":"ASSISTANT_FIXTURE_SECRET-part-table-reasoning"})
                .to_string()
        ],
    )
    .unwrap();
    db.execute(
        "INSERT INTO part(id,message_id,session_id,time_created,time_updated,data)
         VALUES ('prt_2','msg_part_table_reply','ses_part_table',?1,?1,?2)",
        params![
            1_794_650_501_080i64,
            json!({"type":"text","text":"Second part-table text."}).to_string()
        ],
    )
    .unwrap();
    insert_message(
        &db,
        "msg_part_table_idle",
        "ses_part_table",
        "idle",
        30,
        1_794_650_501_090,
        &json!({"outcome":"succeeded"}),
    );
    let (cursor, records) = collect_observations(&path);
    let part_table = assistant_observations(&records, "ses_part_table");
    assert_eq!(part_table.len(), 1);
    let proven = prove_one(&path, &cursor, "ses_part_table", &part_table[0], None).unwrap();
    assert_eq!(
        proven.replies.get(&part_table[0].event_id).unwrap().text,
        "First part-table text.\n\nSecond part-table text."
    );
}

fn standalone_reply(label: &str, parts: &[&str]) -> (Scratch, PathBuf, String, Obs) {
    let (scratch, path, db) = standalone_db(label, false);
    insert_session(&db, "ses_long", None);
    insert_message(
        &db,
        "msg_long_user",
        "ses_long",
        "user",
        10,
        1_794_650_501_000,
        &json!({"text": "Long request"}),
    );
    insert_message(
        &db,
        "msg_long_reply",
        "ses_long",
        "assistant",
        20,
        1_794_650_501_020,
        &json!({"finish":"stop","content":[]}),
    );
    for (index, part) in parts.iter().enumerate() {
        insert_part(
            &db,
            "msg_long_reply",
            "ses_long",
            index as i64,
            "text",
            1_794_650_501_020,
            &json!({"type":"text","text":part}),
        );
    }
    insert_message(
        &db,
        "msg_long_idle",
        "ses_long",
        "idle",
        30,
        1_794_650_501_030,
        &json!({"outcome":"succeeded"}),
    );
    drop(db);
    let (cursor, records) = collect_observations(&path);
    let observations = assistant_observations(&records, "ses_long");
    assert_eq!(observations.len(), 1);
    (scratch, path, cursor, observations[0].clone())
}

#[test]
fn long_reply_boundaries_are_exact_and_truncate_only_above_16_kib() {
    for len in [8 * 1024usize, 16 * 1024] {
        let original = "a".repeat(len);
        let (_scratch, path, cursor, reply) =
            standalone_reply(&format!("bound-{len}"), &[&original]);
        let proven = prove_one(&path, &cursor, "ses_long", &reply, None).unwrap();
        let proved = proven.replies.get(&reply.event_id).unwrap();
        assert!(!proved.truncated, "len {len}");
        assert_eq!(proved.full_bytes, len);
        assert_eq!(proved.text, original);
        assert_eq!(proved.text_limit_bytes, HARNESS_TEXT_LIMIT);
    }

    // Exactly above the harness excerpt limit: a UTF-8-safe prefix plus exact
    // full length and a stable admission proof.
    let mut original = "a".repeat(16_383);
    original.push('界');
    assert_eq!(original.len(), 16_386);
    let (_scratch, path, cursor, reply) = standalone_reply("cut-inside-multibyte", &[&original]);
    let proven = prove_one(&path, &cursor, "ses_long", &reply, None).unwrap();
    let proved = proven.replies.get(&reply.event_id).unwrap();
    assert!(proved.truncated);
    assert_eq!(proved.full_bytes, original.len());
    assert_eq!(proved.text, "a".repeat(16_383));
    assert!(original.starts_with(&proved.text));
    assert_eq!(
        proved.ending.as_deref(),
        Some(&original[original.len() - 16 * 1024..])
    );
    assert!(!proved.text.contains('\u{FFFD}'));
    let proof = proved.admitted_proof.clone();
    let again = prove_one(&path, &cursor, "ses_long", &reply, Some(&proof)).unwrap();
    assert_eq!(
        again.replies.get(&reply.event_id).unwrap().text,
        proved.text
    );

    let cjk = "界".repeat(6_000);
    let (_scratch, path, cursor, reply) = standalone_reply("cut-cjk", &[&cjk]);
    let proven = prove_one(&path, &cursor, "ses_long", &reply, None).unwrap();
    let proved = proven.replies.get(&reply.event_id).unwrap();
    assert!(proved.truncated);
    assert_eq!(proved.full_bytes, cjk.len());
    assert_eq!(proved.text.len(), 16_383);
    assert!(cjk.starts_with(&proved.text));
    let ending = proved.ending.as_ref().expect("verified ending");
    assert!(ending.len() <= 16 * 1024);
    assert!(cjk.ends_with(ending));
    assert!(cjk.is_char_boundary(cjk.len() - ending.len()));
    assert!(!proved.text.contains('\u{FFFD}') && !ending.contains('\u{FFFD}'));
}

#[test]
fn reported_9_9_kb_and_18_9_kb_replies_never_vanish() {
    let tail = "TAIL_CANARY_AFTER_CUT";
    let text_9_9 = format!("{}{tail}", "b".repeat(10_137 - tail.len()));
    let (fixture, path, cursor, reply) = standalone_reply("reported-9-9kb", &[&text_9_9]);
    let proven = prove_one(&path, &cursor, "ses_long", &reply, None).unwrap();
    let proved = proven.replies.get(&reply.event_id).unwrap();
    assert!(!proved.truncated, "9.9 KB fits the 16 KiB harness limit");
    assert_eq!(proved.full_bytes, text_9_9.len());
    assert_eq!(proved.text, text_9_9);
    drop(fixture);

    let text_18_9 = format!("{}{tail}", "c".repeat(19_353 - tail.len()));
    let (_fixture, path, cursor, reply) = standalone_reply("reported-18-9kb", &[&text_18_9]);
    let proven = prove_one(&path, &cursor, "ses_long", &reply, None).unwrap();
    let proved = proven.replies.get(&reply.event_id).unwrap();
    assert!(proved.truncated);
    assert_eq!(proved.full_bytes, 19_353);
    assert_eq!(proved.text.len(), HARNESS_TEXT_LIMIT);
    assert!(text_18_9.starts_with(&proved.text));
    assert!(!proved.text.contains(tail));
    let ending = proved.ending.as_ref().expect("verified ending");
    assert!(ending.ends_with(tail));
    assert!(text_18_9.ends_with(ending));
    assert!(!proved.text.contains('\u{FFFD}') && !ending.contains('\u{FFFD}'));
    let proof = proved.admitted_proof.clone();

    // Rewriting only the unseen tail changes the exact proof.
    Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE session_part SET data=?1 WHERE message_id='msg_long_reply' AND ordinal=0",
            [
                json!({"type":"text","text":text_18_9.replace(tail, "TAIL_CHANGED_AFTER_CUT")})
                    .to_string(),
            ],
        )
        .unwrap();
    let rewritten = prove_one(&path, &cursor, "ses_long", &reply, Some(&proof)).unwrap();
    assert!(rewritten.replies.is_empty());
}

#[test]
fn multipart_reply_boundary_and_64_kib_proof_limit_are_explicit() {
    let first = "a".repeat(10_000);
    let second = "b".repeat(10_000);
    let (_scratch, path, cursor, reply) = standalone_reply("multi-part", &[&first, &second]);
    let proven = prove_one(&path, &cursor, "ses_long", &reply, None).unwrap();
    let proved = proven.replies.get(&reply.event_id).unwrap();
    assert!(proved.truncated);
    assert_eq!(proved.full_bytes, 20_002);
    assert_eq!(proved.text.len(), HARNESS_TEXT_LIMIT);
    assert!(proved.text.starts_with(&format!("{first}\n\n")));
    assert!(
        proved
            .text
            .ends_with(&"b".repeat(HARNESS_TEXT_LIMIT - first.len() - 2))
    );

    let huge_first = "x".repeat(140 * 1024);
    let huge_second = "y".repeat(140 * 1024);
    let (_scratch, path, cursor, reply) =
        standalone_reply("over-proof-limit", &[&huge_first, &huge_second]);
    let error = prove_one(&path, &cursor, "ses_long", &reply, None)
        .err()
        .unwrap();
    assert!(error.to_string().contains("256 KiB proof limit"), "{error}");
}

#[test]
fn seventy_thousand_character_reply_returns_verified_ending_with_proof() {
    let tail = "VERIFIED_TAIL_70K";
    let mut original = "a".repeat(70_000 - tail.len());
    original.push_str(tail);
    let (_scratch, path, cursor, reply) = standalone_reply("seventy-k", &[&original]);
    let proven = prove_one(&path, &cursor, "ses_long", &reply, None).unwrap();
    let proved = proven.replies.get(&reply.event_id).unwrap();
    assert!(proved.truncated);
    assert_eq!(proved.full_bytes, 70_000);
    assert_eq!(proved.text.len(), HARNESS_TEXT_LIMIT);
    assert!(original.starts_with(&proved.text));
    let ending = proved.ending.as_ref().expect("verified ending");
    assert!(ending.ends_with(tail));
    assert!(original.ends_with(ending));
    let proof = proved.admitted_proof.clone();
    let again = prove_one(&path, &cursor, "ses_long", &reply, Some(&proof)).unwrap();
    assert_eq!(
        again
            .replies
            .get(&reply.event_id)
            .unwrap()
            .ending
            .as_deref(),
        Some(ending.as_str())
    );

    // Rewriting any unseen tail byte invalidates the exact admission proof.
    Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE session_part SET data=?1 WHERE message_id='msg_long_reply' AND ordinal=0",
            [
                json!({"type":"text","text":original.replace(tail, "REWRITTEN_TAIL_70")})
                    .to_string(),
            ],
        )
        .unwrap();
    let rewritten = prove_one(&path, &cursor, "ses_long", &reply, Some(&proof)).unwrap();
    assert!(rewritten.replies.is_empty());
}

#[test]
fn trailing_progress_update_is_not_selected_over_final_answer() {
    let (scratch, path, db) = standalone_db("trailing-progress", false);
    insert_session(&db, "ses_long", None);
    insert_message(
        &db,
        "msg_long_user",
        "ses_long",
        "user",
        10,
        1_794_650_501_000,
        &json!({"text": "Long request"}),
    );
    insert_message(
        &db,
        "msg_final",
        "ses_long",
        "assistant",
        20,
        1_794_650_501_020,
        &json!({"finish":"stop","content":[]}),
    );
    insert_part(
        &db,
        "msg_final",
        "ses_long",
        0,
        "text",
        1_794_650_501_020,
        &json!({"type":"text","text":"Substantive final answer."}),
    );
    // A later incidental progress row in the same turn must not displace the
    // substantive visible final answer.
    insert_message(
        &db,
        "msg_progress_after",
        "ses_long",
        "assistant",
        25,
        1_794_650_501_025,
        &json!({"finish":"tool-calls","content":[]}),
    );
    insert_part(
        &db,
        "msg_progress_after",
        "ses_long",
        0,
        "text",
        1_794_650_501_025,
        &json!({"type":"text","text":"INCIDENTAL_PROGRESS_TEXT"}),
    );
    insert_message(
        &db,
        "msg_long_idle",
        "ses_long",
        "idle",
        30,
        1_794_650_501_030,
        &json!({"outcome":"succeeded"}),
    );
    drop(db);
    let (cursor, records) = collect_observations(&path);
    let observations = assistant_observations(&records, "ses_long");
    assert_eq!(observations.len(), 2);
    let mut probed = 0usize;
    let mut proved_final = false;
    for observation in &observations {
        let proven = prove_one(&path, &cursor, "ses_long", observation, None).unwrap();
        if let Some(reply) = proven.replies.get(&observation.event_id) {
            probed += 1;
            assert_eq!(reply.text, "Substantive final answer.");
            assert!(!reply.text.contains("INCIDENTAL_PROGRESS_TEXT"));
            proved_final = true;
        }
    }
    assert_eq!(probed, 1, "only the substantive final answer proves");
    assert!(proved_final);
    drop(scratch);
}

#[test]
fn prompt_source_stamp_binding_round_trips_and_detects_source_change() {
    let (_scratch, path) = fixture_db("stamp");
    let (cursor, records) = collect_observations(&path);
    let reply = &assistant_observations(&records, "ses_assistant_fixture")[1];
    let proven = prove_one(&path, &cursor, "ses_assistant_fixture", reply, None).unwrap();
    let binding = proven.stamp.binding();
    assert!(binding.starts_with("oc-source-v1:"));
    PromptSourceStamp::verify_binding(&path, &binding).unwrap();
    assert!(PromptSourceStamp::from_binding("bad").is_err());
    let replacement = path.with_file_name("stamp-replacement.db");
    fixture_db_at(&replacement);
    fs::rename(&replacement, &path).unwrap();
    assert!(PromptSourceStamp::verify_binding(&path, &binding).is_err());
}
