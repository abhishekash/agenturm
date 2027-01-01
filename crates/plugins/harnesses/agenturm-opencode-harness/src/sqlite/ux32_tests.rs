//! UX32 synthetic evidence for what survives OpenCode ingestion.
//!
//! Two matched native fixtures are built from the current OpenCode SQLite
//! table shapes (`session_v2`, `session_message`, `session_part`, `part`):
//!
//! - **Permitted**: a direct `pytest ...` command with exit 0 and a completed
//!   `edit` tool call, plus a native patch part. Output carries the generic
//!   categories/results (`tool shell succeeded`, `check test passed`,
//!   `tool file succeeded`, `file_change 1`) plus the bounded safe operation
//!   labels `pytest` and `edit` derived from the permitted tool/command
//!   identity, and keeps the raw command, arguments, workdir, edited path, edit
//!   strings, output, prompt and native ids off the wire. No target path is
//!   safe without an explicit `opencode.edit_detail` grant.
//! - **Denied/private twin**: a `denied` shell call, an ambiguous chained shell
//!   command and a `denied` write tool. These remain generic
//!   (`tool shell denied`, `tool shell succeeded`, `tool file denied`), emit no
//!   check and gain no safe operation label or target; every raw sentinel stays
//!   in the native database and never reaches the observation wire or display.
//!
//! All fixtures are synthetic and use temporary files removed on drop.

use super::{UserPromptEvidence, poll, prove_user_prompts};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const PROMPT_PRIVATE: &str = "UX32_PROMPT_PRIVATE do not show";
const ARG_PRIVATE: &str = "UX32_ARG_PRIVATE";
const OUTPUT_PRIVATE: &str = "UX32_OUTPUT_PRIVATE";
const OLD_PRIVATE: &str = "UX32_OLD_PRIVATE";
const NEW_PRIVATE: &str = "UX32_NEW_PRIVATE";
const WORKDIR_PRIVATE: &str = "/ux32/private/workspace";
const EDIT_PATH_PRIVATE: &str = "/ux32/private/workspace/src/module.rs";
const COMMAND_PRIVATE: &str = "pytest tests/ux32_private_case.py -q --token UX32_ARG_PRIVATE";
const FAILED_COMMAND_PRIVATE: &str =
    "cargo clippy --workspace --manifest-path /ux32/private/workspace/Cargo.toml";
const REASON_PRIVATE: &str = "UX32_PROVIDER_REASON_PRIVATE";
const COMPACTION_PRIVATE: &str = "UX32_COMPACTION_PRIVATE";

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "agenturm-ux32-opencode-{label}-{}-{}",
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

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// Current OpenCode SQLite source shape plus the optional session relationship
/// columns and the newer native `part` table used for patch evidence.
fn create_schema(db: &Connection) {
    db.execute_batch(
        "CREATE TABLE session_v2(
            id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            slug TEXT NOT NULL,
            directory TEXT NOT NULL,
            title TEXT,
            version TEXT NOT NULL,
            time_created INTEGER NOT NULL,
            time_updated INTEGER NOT NULL,
            parent_id TEXT,
            fork_session_id TEXT
        );
        CREATE TABLE session_message(
            id TEXT PRIMARY KEY,
            session_id TEXT NOT NULL,
            type TEXT NOT NULL,
            seq INTEGER NOT NULL,
            time_created INTEGER NOT NULL,
            time_updated INTEGER NOT NULL,
            data TEXT NOT NULL
        );
        CREATE TABLE session_part(
            message_id TEXT NOT NULL,
            session_id TEXT NOT NULL,
            ordinal INTEGER NOT NULL,
            type TEXT NOT NULL,
            call_id TEXT,
            time_created INTEGER NOT NULL,
            time_updated INTEGER NOT NULL,
            data TEXT NOT NULL,
            PRIMARY KEY(message_id, ordinal)
        );
        CREATE TABLE part(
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

fn insert_session(
    db: &Connection,
    id: &str,
    updated: i64,
    parent: Option<&str>,
    fork: Option<&str>,
) {
    db.execute(
        "INSERT INTO session_v2
         (id,project_id,slug,directory,title,version,time_created,time_updated,parent_id,fork_session_id)
         VALUES (?1,'synthetic-project','ux32',?2,?3,'2.2.5',?4,?4,?5,?6)",
        params![
            id,
            WORKDIR_PRIVATE,
            "UX32 synthetic fixture",
            updated - 100,
            parent,
            fork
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

fn insert_tool_part(
    db: &Connection,
    message: &str,
    session: &str,
    ordinal: i64,
    call_id: &str,
    updated: i64,
    data: &Value,
) {
    db.execute(
        "INSERT INTO session_part
         (message_id,session_id,ordinal,type,call_id,time_created,time_updated,data)
         VALUES (?1,?2,?3,'tool',?4,?5,?5,?6)",
        params![
            message,
            session,
            ordinal,
            call_id,
            updated,
            data.to_string()
        ],
    )
    .unwrap();
}

fn insert_patch_part(
    db: &Connection,
    id: &str,
    message: &str,
    session: &str,
    updated: i64,
    files: Value,
) {
    let data = json!({
        "type": "patch",
        "files": files,
        "hash": "a".repeat(40),
    });
    db.execute(
        "INSERT INTO part (id,message_id,session_id,time_created,time_updated,data)
         VALUES (?1,?2,?3,?4,?4,?5)",
        params![id, message, session, updated, data.to_string()],
    )
    .unwrap();
}

fn tool_data(name: &str, status: &str, input: Value, exit: Option<i64>, output: &str) -> Value {
    let mut metadata = serde_json::Map::new();
    if let Some(exit) = exit {
        metadata.insert("exit".into(), json!(exit));
        metadata.insert("status".into(), json!("completed"));
    }
    json!({
        "type": "tool",
        "id": format!("call_{name}"),
        "name": name,
        "state": {
            "status": status,
            "input": input,
            "metadata": Value::Object(metadata),
            "content": [{"type": "text", "text": output}],
        },
        "time": {"ran": 1_794_650_400_021_u64, "completed": 1_794_650_400_022_u64},
    })
}

/// Permitted synthetic session: safe direct test command, completed edit tool
/// and a valid native patch part.
fn permitted_fixture() -> (Scratch, PathBuf) {
    let scratch = Scratch::new("permitted");
    let path = scratch.path();
    let now = now_ms();
    let db = Connection::open(&path).unwrap();
    create_schema(&db);
    insert_session(&db, "ses_ux32_permitted", now, None, None);
    insert_message(
        &db,
        "msg_ux32_permitted_user",
        "ses_ux32_permitted",
        "user",
        1,
        now - 30,
        &json!({"text": PROMPT_PRIVATE}),
    );
    insert_message(
        &db,
        "msg_ux32_permitted_assistant",
        "ses_ux32_permitted",
        "assistant",
        2,
        now - 20,
        &json!({"content": [], "time": {"completed": now - 20}}),
    );
    insert_message(
        &db,
        "msg_ux32_permitted_idle",
        "ses_ux32_permitted",
        "idle",
        3,
        now - 10,
        &json!({"outcome": "succeeded"}),
    );
    insert_tool_part(
        &db,
        "msg_ux32_permitted_assistant",
        "ses_ux32_permitted",
        1,
        "call_shell_safe",
        now - 20,
        &tool_data(
            "shell",
            "completed",
            json!({"command": COMMAND_PRIVATE, "workdir": WORKDIR_PRIVATE}),
            Some(0),
            OUTPUT_PRIVATE,
        ),
    );
    insert_tool_part(
        &db,
        "msg_ux32_permitted_assistant",
        "ses_ux32_permitted",
        2,
        "call_edit_safe",
        now - 20,
        &tool_data(
            "edit",
            "completed",
            json!({
                "path": EDIT_PATH_PRIVATE,
                "oldString": OLD_PRIVATE,
                "newString": NEW_PRIVATE
            }),
            None,
            OUTPUT_PRIVATE,
        ),
    );
    insert_patch_part(
        &db,
        "prt_ux32_permitted_patch",
        "msg_ux32_permitted_assistant",
        "ses_ux32_permitted",
        now - 15,
        json!([EDIT_PATH_PRIVATE]),
    );
    (scratch, path)
}

/// Denied/private twin: denied shell, ambiguous chained shell and denied write,
/// plus a malformed private patch that must be withheld without a fact.
fn denied_fixture() -> (Scratch, PathBuf) {
    let scratch = Scratch::new("denied");
    let path = scratch.path();
    let now = now_ms();
    let db = Connection::open(&path).unwrap();
    create_schema(&db);
    insert_session(&db, "ses_ux32_denied", now, None, None);
    insert_message(
        &db,
        "msg_ux32_denied_user",
        "ses_ux32_denied",
        "user",
        1,
        now - 30,
        &json!({"text": PROMPT_PRIVATE}),
    );
    insert_message(
        &db,
        "msg_ux32_denied_assistant",
        "ses_ux32_denied",
        "assistant",
        2,
        now - 20,
        &json!({"content": []}),
    );
    insert_message(
        &db,
        "msg_ux32_denied_idle",
        "ses_ux32_denied",
        "idle",
        3,
        now - 10,
        &json!({"outcome": "succeeded"}),
    );
    insert_tool_part(
        &db,
        "msg_ux32_denied_assistant",
        "ses_ux32_denied",
        1,
        "call_shell_denied",
        now - 20,
        &tool_data(
            "shell",
            "denied",
            json!({"command": COMMAND_PRIVATE, "workdir": WORKDIR_PRIVATE}),
            None,
            OUTPUT_PRIVATE,
        ),
    );
    insert_tool_part(
        &db,
        "msg_ux32_denied_assistant",
        "ses_ux32_denied",
        2,
        "call_shell_ambiguous",
        now - 20,
        &tool_data(
            "shell",
            "completed",
            json!({
                "command": format!("{COMMAND_PRIVATE} && cat {EDIT_PATH_PRIVATE}"),
                "workdir": WORKDIR_PRIVATE
            }),
            Some(0),
            OUTPUT_PRIVATE,
        ),
    );
    insert_tool_part(
        &db,
        "msg_ux32_denied_assistant",
        "ses_ux32_denied",
        3,
        "call_write_denied",
        now - 20,
        &tool_data(
            "write",
            "denied",
            json!({"path": EDIT_PATH_PRIVATE, "content": NEW_PRIVATE}),
            None,
            OUTPUT_PRIVATE,
        ),
    );
    insert_patch_part(
        &db,
        "prt_ux32_denied_patch",
        "msg_ux32_denied_assistant",
        "ses_ux32_denied",
        now - 15,
        json!([format!("{EDIT_PATH_PRIVATE}\nprivate")]),
    );
    (scratch, path)
}

fn poll_records(path: &Path) -> (Value, Vec<Value>) {
    let batch = poll(path, "harness.opencode", "", 256, 1024 * 1024).unwrap();
    let records = batch["records"].as_array().unwrap().clone();
    (batch, records)
}

fn kind(record: &Value) -> &str {
    record["kind"].as_str().unwrap()
}

fn payload(record: &Value) -> &Value {
    &record["payload"]
}

fn facts_of_kind<'a>(records: &'a [Value], record_kind: &str) -> Vec<&'a Value> {
    records
        .iter()
        .filter(|record| kind(record) == record_kind)
        .collect()
}

/// UX32-02: a permitted command/operation name keeps its generic category and
/// check category and adds only bounded safe operation metadata (`pytest` for
/// the direct test command and `edit` for the completed built-in edit tool).
/// Raw prompt, command, arguments, workdir, edit path, edit strings, output and
/// native ids never cross the adapter boundary; targets remain withheld without
/// a grant.
#[test]
fn permitted_fixture_enriches_safe_operation_labels_and_withholds_raw_fields() {
    let (_scratch, path) = permitted_fixture();
    let (batch, records) = poll_records(&path);

    let messages = facts_of_kind(&records, "message");
    assert_eq!(
        messages
            .iter()
            .map(|record| payload(record).clone())
            .collect::<Vec<_>>(),
        vec![json!({"role":"user"}), json!({"role":"assistant"})]
    );

    let tools = facts_of_kind(&records, "tool");
    let shell = tools
        .iter()
        .find(|record| payload(record)["category"] == "shell")
        .expect("generic shell tool fact");
    assert_eq!(
        payload(shell),
        &json!({"category":"shell","result":"succeeded","operation":"pytest"}),
        "permitted direct pytest invocation keeps only the safe operation name"
    );
    let file = tools
        .iter()
        .find(|record| payload(record)["category"] == "file")
        .expect("generic file tool fact");
    assert_eq!(
        payload(file),
        &json!({"category":"file","result":"succeeded","operation":"edit"}),
        "completed edit tool keeps only the safe operation name"
    );

    let checks = facts_of_kind(&records, "check");
    assert_eq!(checks.len(), 1);
    assert_eq!(
        payload(checks[0]),
        &json!({"category":"test","result":"passed"}),
        "pytest collapses to the generic test check category"
    );
    assert_eq!(checks[0]["identity"], shell["identity"]);
    assert_eq!(checks[0]["time_ns"], shell["time_ns"]);
    assert_ne!(checks[0]["event_id"], shell["event_id"]);
    assert!(checks[0]["identity"]["operation_id"].is_string());
    assert!(checks[0]["identity"]["turn_id"].is_string());

    let changes = facts_of_kind(&records, "file_change");
    assert_eq!(changes.len(), 1);
    assert_eq!(payload(changes[0])["files"], 1);
    assert_eq!(payload(changes[0])["digest"].as_str().unwrap().len(), 64);
    assert!(changes[0]["identity"]["turn_id"].is_string());
    assert!(changes[0]["identity"]["operation_id"].is_string());

    for record in &records {
        assert!(
            record["identity"].get("worker_id").is_none(),
            "OpenCode never attributes a worker id: {record}"
        );
    }
    assert!(facts_of_kind(&records, "worker_spawn").is_empty());
    assert!(facts_of_kind(&records, "worker_launch").is_empty());

    let wire = batch.to_string();
    assert!(wire.contains("\"operation\":\"pytest\""));
    assert!(wire.contains("\"operation\":\"edit\""));
    for private in [
        PROMPT_PRIVATE,
        ARG_PRIVATE,
        OUTPUT_PRIVATE,
        OLD_PRIVATE,
        NEW_PRIVATE,
        WORKDIR_PRIVATE,
        EDIT_PATH_PRIVATE,
        COMMAND_PRIVATE,
        "tests/ux32_private_case.py",
        "msg_ux32_permitted",
        "prt_ux32_permitted",
        "call_shell_safe",
    ] {
        assert!(!wire.contains(private), "wire leaked {private}: {wire}");
    }

    // The request text is withheld from observations and is only recoverable
    // through the exact admitted prompt proof and current-source recheck.
    let user = messages
        .iter()
        .find(|record| payload(record)["role"] == "user")
        .expect("user message fact");
    let cursor = batch["cursor"].as_str().unwrap();
    let proofs: Vec<&str> = cursor.split(':').skip(5).collect();
    assert!(!proofs.is_empty(), "poll retains the user row proof");
    let admitted = format!("oc5:{}", proofs.join(":"));
    let evidence = || UserPromptEvidence {
        event_id: user["event_id"].as_str().unwrap(),
        turn_id: user["identity"]["turn_id"].as_str().unwrap(),
        revision: user["revision"].as_u64().unwrap() as u32,
        observed_at_unix_ns: user["time_ns"].as_str().unwrap().parse().unwrap(),
        admitted_proof: Some(&admitted),
    };
    let proven = prove_user_prompts(&path, cursor, "ses_ux32_permitted", &[evidence()]).unwrap();
    assert_eq!(
        proven
            .texts
            .get(user["event_id"].as_str().unwrap())
            .map(String::as_str),
        Some(PROMPT_PRIVATE)
    );
    let mut wrong = evidence();
    wrong.admitted_proof =
        Some("oc5:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
    let denied = prove_user_prompts(&path, cursor, "ses_ux32_permitted", &[wrong]).unwrap();
    assert!(denied.texts.is_empty(), "a wrong proof discloses nothing");
}

/// UX32-01 denied/private twin: denied and ambiguous operations stay generic,
/// emit no check or change fact, and gain no operation metadata. The malformed
/// private patch is withheld without a diagnostic or partial path.
#[test]
fn denied_and_ambiguous_twin_stays_generic_and_withholds_private_fields() {
    let (_scratch, path) = denied_fixture();
    let (batch, records) = poll_records(&path);

    let tools: Vec<Value> = facts_of_kind(&records, "tool")
        .into_iter()
        .map(|record| payload(record).clone())
        .collect();
    assert_eq!(
        tools,
        vec![
            json!({"category":"shell","result":"denied"}),
            json!({"category":"shell","result":"succeeded"}),
            json!({"category":"file","result":"denied"}),
        ],
        "denied and ambiguous operations keep generic categories/results only"
    );
    assert!(
        facts_of_kind(&records, "check").is_empty(),
        "denied and ambiguous shell commands never become checks"
    );
    assert!(
        facts_of_kind(&records, "file_change").is_empty(),
        "control-bearing private patch is withheld without a partial fact"
    );

    let wire = batch.to_string();
    assert!(
        !wire.contains("\"operation\":"),
        "denied and ambiguous operations carry no safe label: {wire}"
    );
    for private in [
        PROMPT_PRIVATE,
        ARG_PRIVATE,
        OUTPUT_PRIVATE,
        NEW_PRIVATE,
        WORKDIR_PRIVATE,
        EDIT_PATH_PRIVATE,
        COMMAND_PRIVATE,
        "tests/ux32_private_case.py",
        "pytest",
        "call_shell_denied",
        "call_shell_ambiguous",
        "call_write_denied",
    ] {
        assert!(
            !wire.contains(private),
            "denied twin leaked {private}: {wire}"
        );
    }
}

/// UX32-01 unsupported message diagnostic: any native `session_message` type
/// outside user/assistant/idle becomes a bounded source-scoped diagnostic. The
/// diagnostic carries only code and severity; raw row data never crosses.
#[test]
fn unsupported_message_becomes_diagnostic_without_row_content() {
    let scratch = Scratch::new("unsupported");
    let path = scratch.path();
    let now = now_ms();
    let db = Connection::open(&path).unwrap();
    create_schema(&db);
    insert_session(&db, "ses_ux32_unsupported", now, None, None);
    insert_message(
        &db,
        "msg_ux32_unsupported_user",
        "ses_ux32_unsupported",
        "user",
        1,
        now - 30,
        &json!({"text": PROMPT_PRIVATE}),
    );
    insert_message(
        &db,
        "msg_ux32_unsupported_asst",
        "ses_ux32_unsupported",
        "assistant",
        2,
        now - 20,
        &json!({}),
    );
    insert_message(
        &db,
        "msg_ux32_unsupported_compaction",
        "ses_ux32_unsupported",
        "compaction",
        3,
        now - 10,
        &json!({"summary": COMPACTION_PRIVATE}),
    );

    let (batch, records) = poll_records(&path);
    let diagnostics = facts_of_kind(&records, "diagnostic");
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(
        payload(diagnostics[0]),
        &json!({"code":"unsupported_opencode_message","severity":"warning"})
    );
    assert!(
        diagnostics[0].get("identity").is_none(),
        "adapter diagnostic is source-scoped, not session-attributed"
    );
    assert!(
        diagnostics[0]["event_id"]
            .as_str()
            .unwrap()
            .starts_with("oc:")
    );
    let wire = batch.to_string();
    assert!(!wire.contains(COMPACTION_PRIVATE));
    assert!(!wire.contains(PROMPT_PRIVATE));
    assert!(!wire.contains("\"compaction\""));
}

/// UX32-01 failure/exit/retry/worker trace: nonzero shell exit and timeout
/// flags become failed tool/check facts without the exit value; provider idle
/// failure keeps only the bounded status/retry reason code; session relations
/// are session-level edges and no worker identity or worker lifecycle fact is
/// invented.
#[test]
fn failure_retry_and_relationship_fields_keep_only_bounded_metadata() {
    let scratch = Scratch::new("failure");
    let path = scratch.path();
    let now = now_ms();
    let db = Connection::open(&path).unwrap();
    create_schema(&db);
    insert_session(
        &db,
        "ses_ux32_child",
        now,
        Some("ses_ux32_parent"),
        Some("ses_ux32_origin"),
    );
    insert_message(
        &db,
        "msg_ux32_child_user",
        "ses_ux32_child",
        "user",
        1,
        now - 40,
        &json!({"text": PROMPT_PRIVATE}),
    );
    insert_message(
        &db,
        "msg_ux32_child_asst",
        "ses_ux32_child",
        "assistant",
        2,
        now - 30,
        &json!({"content": []}),
    );
    insert_tool_part(
        &db,
        "msg_ux32_child_asst",
        "ses_ux32_child",
        1,
        "call_failed_shell",
        now - 30,
        &tool_data(
            "shell",
            "completed",
            json!({
                "command": FAILED_COMMAND_PRIVATE,
                "workdir": WORKDIR_PRIVATE
            }),
            Some(101),
            OUTPUT_PRIVATE,
        ),
    );
    insert_message(
        &db,
        "msg_ux32_child_idle",
        "ses_ux32_child",
        "idle",
        3,
        now - 20,
        &json!({
            "outcome": "failed",
            "error": {
                "type": "provider.api",
                "status": 429,
                "retryAfterMs": 2500,
                "message": REASON_PRIVATE,
                "response": {"body": format!("{{\"error\":\"{REASON_PRIVATE}\"}}")}
            }
        }),
    );

    let (batch, records) = poll_records(&path);
    let tools = facts_of_kind(&records, "tool");
    assert_eq!(
        payload(tools[0]),
        &json!({"category":"shell","result":"failed","operation":"cargo clippy"})
    );
    let checks = facts_of_kind(&records, "check");
    assert_eq!(checks.len(), 1);
    assert_eq!(
        payload(checks[0]),
        &json!({"category":"lint","result":"failed"})
    );
    assert_eq!(checks[0]["identity"], tools[0]["identity"]);

    let failed_lifecycles: Vec<&Value> = facts_of_kind(&records, "lifecycle")
        .into_iter()
        .filter(|record| payload(record)["state"] == "failed")
        .collect();
    assert_eq!(
        failed_lifecycles.len(),
        2,
        "idle turn and session lifecycle"
    );
    for lifecycle in &failed_lifecycles {
        assert_eq!(
            payload(lifecycle),
            &json!({
                "state":"failed",
                "reason_code":"provider_http_429_retry_ms_2500"
            }),
            "provider failure keeps bounded status and retry delay only"
        );
    }

    let relationships: Vec<&Value> = facts_of_kind(&records, "relationship");
    assert_eq!(relationships.len(), 2);
    assert!(relationships.iter().any(|record| payload(record)
        == &json!({"relationship_kind":"delegated","parent_session_id":"ses_ux32_parent"})));
    assert!(relationships.iter().any(|record| payload(record)
        == &json!({"relationship_kind":"forked","parent_session_id":"ses_ux32_origin"})));
    for record in &records {
        assert!(record["identity"].get("worker_id").is_none());
    }
    assert!(facts_of_kind(&records, "worker_spawn").is_empty());
    assert!(facts_of_kind(&records, "worker_launch").is_empty());

    let wire = batch.to_string();
    assert!(wire.contains("\"operation\":\"cargo clippy\""));
    for private in [
        PROMPT_PRIVATE,
        OUTPUT_PRIVATE,
        WORKDIR_PRIVATE,
        FAILED_COMMAND_PRIVATE,
        REASON_PRIVATE,
        "\"exit\"",
        "msg_ux32_child_user",
    ] {
        assert!(
            !wire.contains(private),
            "failure wire leaked {private}: {wire}"
        );
    }
    // The retry delay is encoded only inside the bounded lifecycle reason code.
    assert!(wire.contains("provider_http_429_retry_ms_2500"));
}
