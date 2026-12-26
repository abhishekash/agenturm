use agenturm_kernel::{
    ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationQuery,
    ObservationStore,
};
use agenturm_store::Store;
use agenturm_store::physical_compaction::COMPACTION_SCHEMA;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

fn observation(event: &str, session: &str, category: &str) -> Observation {
    Observation {
        harness_id: ExtensionId::parse("harness.fixture").unwrap(),
        event_id: event.into(),
        revision: 0,
        identity: ObservationIdentity::session(session),
        observed_at_unix_ns: 1,
        kind: ObservationKind::Activity {
            category: category.into(),
        },
    }
}

fn add_free_pages(db: &Path) {
    let connection = Connection::open(db).unwrap();
    connection
        .execute_batch("PRAGMA journal_mode=WAL;")
        .unwrap();
    connection
        .execute(
            "INSERT INTO agenturm_store_meta(key, value)
             VALUES ('v2_b06_cli_padding', zeroblob(?1))",
            [2_i64 * 1024 * 1024],
        )
        .unwrap();
    connection
        .execute(
            "DELETE FROM agenturm_store_meta WHERE key = 'v2_b06_cli_padding'",
            [],
        )
        .unwrap();
    connection
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .unwrap();
    drop(connection);
}

fn create_fixture(db: &Path, session: &str, category: &str) {
    {
        let mut store = Store::open_collector(db).unwrap();
        store
            .commit(
                "harness.fixture",
                None,
                "cursor-fixture",
                &[
                    observation("fixture-event-a", session, category),
                    observation("fixture-event-b", session, category),
                ],
            )
            .unwrap();
    }
    add_free_pages(db);
}

fn event_ids(db: &Path) -> Vec<String> {
    let store = Store::open_read_only(db).unwrap();
    let page = store
        .query_observations(&ObservationQuery::latest(100))
        .unwrap();
    let mut ids = page
        .observations
        .iter()
        .map(|row| row.event_id.clone())
        .collect::<Vec<_>>();
    ids.sort();
    ids
}

#[test]
fn conditional_compaction_respects_saved_budget_without_deleting_history() {
    let scratch = Scratch::new("conditional");
    let db = scratch.root.join("history.sqlite");
    create_fixture(&db, "session", "work");
    let ids = event_ids(&db);
    let run = || {
        json(&run_storage_ok(
            &scratch,
            &["compact", "--if-over-budget", "--db", path(&db), "--json"],
        ))
    };
    let configure = |mib: &str| {
        run_storage_ok(
            &scratch,
            &["configure", "--max-size-mib", mib, "--db", path(&db)],
        )
    };
    assert_eq!(run()["saved_budget"]["skipped"], "no_finite_saved_budget");
    configure("100");
    assert_eq!(run()["saved_budget"]["skipped"], "within_budget");
    configure("1");
    let before = directory_snapshot(&scratch.root);
    let preview = json(&run_storage_ok(
        &scratch,
        &[
            "compact",
            "--if-over-budget",
            "--dry-run",
            "--db",
            path(&db),
            "--json",
        ],
    ));
    assert_eq!(directory_snapshot(&scratch.root), before);
    assert_eq!(preview["saved_budget"]["budget_bytes"], 1048576);
    let result = run();
    assert_eq!(result["logical_equivalence_verified"], true);
    assert!(result["reclaimed_bytes"].as_u64().unwrap() > 0);
    assert_eq!(
        result["saved_budget"]["remaining_overage_bytes"],
        result["after"]["total_bytes"]
            .as_u64()
            .unwrap()
            .saturating_sub(1048576)
    );
    assert!(run()["saved_budget"]["skipped"].is_string());
    assert_eq!(event_ids(&db), ids);
}

#[test]
fn over_budget_guidance_keeps_the_explicit_database() {
    let scratch = Scratch::new("preview-target");
    let archive = scratch.root.join("private archive.sqlite");
    create_fixture(&archive, "archive-session", "work");
    let default_directory = scratch.state.join("agenturm-rust");
    fs::create_dir_all(&default_directory).unwrap();
    let default_db = default_directory.join("history.sqlite");

    for (db, profile, budget) in [
        (&archive, "balanced", "1"),
        (&default_db, "lightweight", "100"),
    ] {
        run_storage_ok(
            &scratch,
            &[
                "configure",
                "--profile",
                profile,
                "--max-size-mib",
                budget,
                "--db",
                path(db),
            ],
        );
        run_storage_ok(
            &scratch,
            &["cleanup", "--init-protection", "--db", path(db)],
        );
    }

    let before = directory_snapshot(&scratch.root);
    let status = run_storage_ok(&scratch, &["status", "--db", path(&archive)]);
    let guidance = String::from_utf8(status.stdout).unwrap();
    assert!(guidance.contains("same value you passed to storage status --db"));
    let default_status = run_storage_ok(&scratch, &["status"]);
    let default_status = String::from_utf8(default_status.stdout).unwrap();
    assert!(!default_status.contains("Over budget:"));

    let follow = |guidance: &str, command: &str, target: &Path| {
        let line = guidance
            .lines()
            .filter_map(|line| line.strip_prefix("  agenturm storage "))
            .find(|line| line.starts_with(command))
            .unwrap_or_else(|| panic!("missing {command} in {guidance}"));
        let args: Vec<_> = line
            .strip_suffix(" --db <path>")
            .expect("follow-up must have an explicit database placeholder")
            .split_ascii_whitespace()
            .chain(["--db", path(target)])
            .collect();
        run_storage(&scratch, &args)
    };

    let compact = follow(&guidance, "compact --if-over-budget --dry-run", &archive);
    assert!(compact.status.success());
    let compact = String::from_utf8(compact.stdout).unwrap();
    let archive_bytes = fs::metadata(&archive).unwrap().len();
    assert!(archive_bytes > fs::metadata(&default_db).unwrap().len());
    assert!(compact.contains(&format!("Before: main={archive_bytes} bytes")));
    assert!(compact.contains("Dry run: true"));

    let cleanup = follow(&guidance, "cleanup --dry-run --use-saved", &archive);
    assert!(cleanup.status.success());
    let confirmation = String::from_utf8(cleanup.stdout).unwrap();
    assert!(confirmation.contains("Saved profile: balanced"));
    assert!(confirmation.contains("the path of the database you previewed"));

    let wrong_target = follow(&confirmation, "cleanup --apply --use-saved", &default_db);
    assert!(!wrong_target.status.success());
    let error = String::from_utf8(wrong_target.stderr).unwrap();
    assert!(error.contains("cleanup preview expired or changed"));
    assert_eq!(directory_snapshot(&scratch.root), before);

    let default_before = directory_snapshot(&default_directory);
    let applied = follow(&confirmation, "cleanup --apply --use-saved", &archive);
    assert!(
        applied.status.success(),
        "{}",
        String::from_utf8_lossy(&applied.stderr)
    );
    let applied = String::from_utf8(applied.stdout).unwrap();
    assert!(applied.contains("removed 2 ·"), "{applied}");
    assert!(event_ids(&archive).is_empty());
    assert_eq!(directory_snapshot(&default_directory), default_before);
    for text in [guidance, compact, confirmation, error, applied] {
        assert!(!text.contains(path(&scratch.root)));
        assert!(!text.contains("private archive.sqlite"));
    }
}

#[test]
fn over_budget_guidance_for_default_history_omits_db_flag() {
    let scratch = Scratch::new("default-preview-target");
    let default_directory = scratch.state.join("agenturm-rust");
    fs::create_dir_all(&default_directory).unwrap();
    let default_db = default_directory.join("history.sqlite");
    create_fixture(&default_db, "default-session", "work");
    run_storage_ok(
        &scratch,
        &[
            "configure",
            "--max-size-mib",
            "1",
            "--db",
            path(&default_db),
        ],
    );

    let status = run_storage_ok(&scratch, &["status"]);
    let guidance = String::from_utf8(status.stdout).unwrap();
    assert!(guidance.contains("Over budget:"));
    let suggestions: Vec<_> = guidance
        .lines()
        .filter_map(|line| line.strip_prefix("  agenturm storage "))
        .collect();
    assert_eq!(
        suggestions,
        [
            "compact --if-over-budget --dry-run",
            "cleanup --dry-run --use-saved",
        ]
    );
}

#[test]
fn compact_cli_contract() {
    let scratch = Scratch::new("contract");
    let db = scratch.root.join("history.sqlite");
    create_fixture(&db, "session-a", "category-a");
    remove_writer_lock(&db);
    let caller_before = directory_snapshot(&scratch.root);

    let dry_json = run_storage(
        &scratch,
        &["compact", "--dry-run", "--db", path(&db), "--json"],
    );
    assert_eq!(
        dry_json.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&dry_json.stderr)
    );
    let report = json(&dry_json);
    assert_eq!(report["schema"], COMPACTION_SCHEMA);
    assert_eq!(report["status"], "ok");
    assert_eq!(report["dry_run"], true);
    assert_eq!(report["supported_local_mode"], true);
    assert_eq!(report["owner_only_permissions"], true);
    assert_eq!(report["integrity_verified"], true);
    assert_eq!(report["logical_equivalence_verified"], true);
    assert_eq!(report["after_projected"], true);
    assert!(report["projection_note"].is_string());
    assert!(report["before"]["main_bytes"].as_u64().unwrap() > 0);
    assert!(report["after"]["main_bytes"].as_u64().unwrap() > 0);
    assert!(
        report["note"]
            .as_str()
            .unwrap()
            .contains("not secure erasure")
    );
    assert_eq!(directory_snapshot(&scratch.root), caller_before);
    assert_temp_clean(&scratch);

    let dry_human = run_storage_ok(&scratch, &["compact", "--dry-run", "--db", path(&db)]);
    let dry_text = String::from_utf8(dry_human.stdout).unwrap();
    assert!(dry_text.contains("Agenturm storage compact: ok"));
    assert!(dry_text.contains("Dry run: true"));
    assert!(dry_text.contains("After (projected):"));
    assert!(dry_text.contains("Projection:"));
    assert!(dry_text.contains("not secure erasure"));
    assert_eq!(directory_snapshot(&scratch.root), caller_before);
    assert_temp_clean(&scratch);

    // Missing path is reported consistently with status/cleanup.
    let missing = scratch.root.join("missing.sqlite");
    let entries_before = entries(&scratch.root);
    let missing_output = run_storage(&scratch, &["compact", "--db", path(&missing), "--json"]);
    assert_eq!(missing_output.status.code(), Some(2));
    let missing_report = json(&missing_output);
    assert_eq!(missing_report["status"], "missing");
    assert!(!missing.exists());
    assert_eq!(entries(&scratch.root), entries_before);
    assert_temp_clean(&scratch);

    // Existing cleanup contract still requires --dry-run.
    let cleanup_refused = run_storage(&scratch, &["cleanup", "--db", path(&db)]);
    assert_ne!(cleanup_refused.status.code(), Some(0));
    assert_eq!(directory_snapshot(&scratch.root), caller_before);
}

#[test]
fn compact_cli_reclaim() {
    let scratch = Scratch::new("reclaim");
    let db = scratch.root.join("history.sqlite");
    create_fixture(&db, "session-r", "category-r");
    let expected_ids = event_ids(&db);
    let before_main = fs::metadata(&db).unwrap().len();
    let before_free: i64 = pragma_i64(&db, "freelist_count");
    assert!(before_free > 0);

    let output = run_storage_ok(&scratch, &["compact", "--db", path(&db), "--json"]);
    let report = json(&output);
    assert_eq!(report["schema"], COMPACTION_SCHEMA);
    assert_eq!(report["status"], "ok");
    assert_eq!(report["dry_run"], false);
    assert_eq!(report["owner_only_permissions"], true);
    assert_eq!(report["integrity_verified"], true);
    assert_eq!(report["logical_equivalence_verified"], true);
    assert_eq!(report["after_projected"], false);
    assert!(report["projection_note"].is_null());
    assert_eq!(report["before"]["main_bytes"], before_main);

    let after_main = fs::metadata(&db).unwrap().len();
    assert!(after_main < before_main, "{before_main} -> {after_main}");
    assert_eq!(report["after"]["main_bytes"], after_main);
    assert!(report["reclaimed_bytes"].as_u64().unwrap() > 0);
    assert!(pragma_i64(&db, "freelist_count") < before_free);
    assert_eq!(entry_mode(&fs::metadata(&db).unwrap()), 0o600);
    assert_eq!(event_ids(&db), expected_ids);
    {
        let store = Store::open_read_only(&db).unwrap();
        store.check_history_integrity().unwrap();
    }
    assert!(
        entries(&scratch.root)
            .iter()
            .all(|name| !name.starts_with(".agenturm-compact-"))
    );
    assert_temp_clean(&scratch);

    let human = run_storage_ok(&scratch, &["compact", "--db", path(&db)]);
    let text = String::from_utf8(human.stdout).unwrap();
    assert!(text.contains("Agenturm storage compact: ok"));
    assert!(text.contains("Dry run: false"));
    assert!(text.contains("Integrity verified: true"));
    assert!(text.contains("not secure erasure"));
    assert_temp_clean(&scratch);
}

#[test]
fn compact_cli_busy() {
    let scratch = Scratch::new("busy");
    let db = scratch.root.join("history.sqlite");
    create_fixture(&db, "session-busy", "category-busy");
    let expected_ids = event_ids(&db);

    // Live cooperative collector in this process is refused by the child CLI.
    let main_len_before = fs::metadata(&db).unwrap().len();
    let mut writer = Store::open_collector(&db).unwrap();
    let output = run_storage(&scratch, &["compact", "--db", path(&db), "--json"]);
    assert_eq!(output.status.code(), Some(2));
    let report = json(&output);
    assert_eq!(report["status"], "error");
    let reason = report["reason"].as_str().unwrap();
    assert!(
        reason.contains("lease") || reason.contains("busy") || reason.contains("exclusive"),
        "unexpected busy reason: {reason}"
    );
    assert_eq!(fs::metadata(&db).unwrap().len(), main_len_before);
    writer
        .commit(
            "harness.fixture",
            Some("cursor-fixture"),
            "cursor-after",
            &[observation("after-busy", "session-busy", "category-busy")],
        )
        .unwrap();
    assert_eq!(event_ids(&db).len(), expected_ids.len() + 1);
    drop(writer);

    // Active SQLite reader transaction in this process is refused by the gate.
    // Capture file bytes before opening the reader: opening and closing the
    // main file in this process would release SQLite's POSIX record locks.
    let main_before = fs::read(&db).unwrap();
    let reader = Connection::open(&db).unwrap();
    reader.execute_batch("BEGIN").unwrap();
    let mut statement = reader
        .prepare("SELECT event_id FROM agenturm_observations ORDER BY event_id")
        .unwrap();
    let mut rows = statement.query([]).unwrap();
    assert!(rows.next().unwrap().is_some());
    let output = run_storage(&scratch, &["compact", "--db", path(&db), "--json"]);
    assert_eq!(
        output.status.code(),
        Some(2),
        "stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json(&output);
    assert_eq!(report["status"], "error");
    let reason = report["reason"].as_str().unwrap();
    assert!(
        reason.contains("busy") || reason.contains("exclusive") || reason.contains("reader"),
        "unexpected reader reason: {reason}"
    );
    drop(rows);
    drop(statement);
    reader.execute_batch("COMMIT").unwrap();
    drop(reader);
    assert_eq!(fs::read(&db).unwrap(), main_before);
}

#[test]
fn compact_cli_private() {
    const PATH_SENTINEL: &str = "SENTINEL-PATH-b06";
    const ID_SENTINEL: &str = "SENTINEL-ID-b06";
    const CONTENT_SENTINEL: &str = "SENTINEL-CONTENT-b06";

    let scratch = Scratch::new(&format!("private-{PATH_SENTINEL}"));
    let db = scratch.root.join(format!("{PATH_SENTINEL}.sqlite"));
    create_fixture(
        &db,
        &format!("{ID_SENTINEL}-session"),
        &format!("{CONTENT_SENTINEL}-category"),
    );

    let json_output = run_storage_ok(&scratch, &["compact", "--db", path(&db), "--json"]);
    let json_text = String::from_utf8(json_output.stdout).unwrap();
    let report: Value = serde_json::from_str(&json_text).unwrap();
    assert_eq!(report["status"], "ok");
    let human_output = run_storage_ok(&scratch, &["compact", "--db", path(&db)]);
    let human_text = String::from_utf8(human_output.stdout).unwrap();
    for output in [json_text, human_text] {
        for secret in [
            PATH_SENTINEL,
            ID_SENTINEL,
            CONTENT_SENTINEL,
            path(&db),
            path(&scratch.root),
            path(&scratch.home),
            path(&scratch.state),
            path(&scratch.tmp),
        ] {
            assert!(
                !output.contains(secret),
                "compaction output leaked private value {secret:?}"
            );
        }
    }
    assert_eq!(entry_mode(&fs::metadata(&db).unwrap()), 0o600);
    assert_temp_clean(&scratch);
}

struct Scratch {
    root: PathBuf,
    home: PathBuf,
    state: PathBuf,
    tmp: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let preferred = PathBuf::from("/tmp/opencode");
        let base = if preferred.is_dir() {
            preferred
        } else {
            std::env::temp_dir()
        };
        let root = base.join(format!(
            "agenturm-storage-compact-{label}-{}-{sequence}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let root = fs::canonicalize(&root).unwrap();
        let home = root.join("home");
        let state = root.join("state");
        let tmp = root.join("tmp");
        fs::create_dir(&tmp).unwrap();
        Self {
            root,
            home,
            state,
            tmp,
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn run_storage(scratch: &Scratch, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_agenturm"))
        .arg("storage")
        .args(args)
        .env_clear()
        .env("HOME", &scratch.home)
        .env("XDG_STATE_HOME", &scratch.state)
        .env("TMPDIR", &scratch.tmp)
        .env("PATH", "")
        .output()
        .unwrap()
}

fn run_storage_ok(scratch: &Scratch, args: &[&str]) -> Output {
    let output = run_storage(scratch, args);
    assert!(
        output.status.success(),
        "storage command failed: stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "invalid storage JSON ({error}): stdout={:?} stderr={:?}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn pragma_i64(db: &Path, pragma: &str) -> i64 {
    let connection = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    connection
        .pragma_query_value(None, pragma, |row| row.get(0))
        .unwrap()
}

fn remove_writer_lock(db: &Path) {
    let lock = db.parent().unwrap().join(format!(
        ".{}.agenturm-writer.lock",
        db.file_name().unwrap().to_string_lossy()
    ));
    let _ = fs::remove_file(lock);
}

fn entries(root: &Path) -> Vec<String> {
    let mut names = fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    names.sort();
    names
}

fn assert_temp_clean(scratch: &Scratch) {
    assert_eq!(
        entries(&scratch.tmp),
        Vec::<String>::new(),
        "private temporary directory was not cleaned up"
    );
}

#[derive(Debug, Eq, PartialEq)]
enum EntryState {
    Dir { mode: u32 },
    File { mode: u32, len: u64, sha256: String },
}

fn directory_snapshot(root: &Path) -> BTreeMap<PathBuf, EntryState> {
    let mut result = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path).unwrap();
            let relative = path.strip_prefix(root).unwrap().to_path_buf();
            let mode = entry_mode(&metadata);
            if metadata.is_dir() {
                result.insert(relative, EntryState::Dir { mode });
                pending.push(path);
            } else if metadata.is_file() {
                result.insert(
                    relative,
                    EntryState::File {
                        mode,
                        len: metadata.len(),
                        sha256: sha256_file(&path),
                    },
                );
            } else {
                panic!("unexpected non-regular fixture entry {}", path.display());
            }
        }
    }
    result
}

fn sha256_file(path: &Path) -> String {
    let digest = Sha256::digest(fs::read(path).unwrap());
    format!("{digest:x}")
}

fn entry_mode(metadata: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o777
}

fn path(value: &Path) -> &str {
    value.to_str().unwrap()
}
