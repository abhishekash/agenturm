use agenturm_kernel::{
    ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationStore,
};
use agenturm_store::storage_profile::{STORAGE_PROFILE_METADATA_KEY, StorageProfile};
use agenturm_store::{Store, WorkspaceLedger};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

const SCHEMA: &str = "agenturm-storage-v2-status/1";

#[test]
fn v2_b03_absent() {
    let scratch = Scratch::new("absent");
    let missing = scratch.root.join("absent.sqlite");
    let entries_before = entries(&scratch.root);

    let output = run_storage(&scratch, &["status", "--db", path(&missing), "--json"]);
    assert_eq!(
        output.status.code(),
        Some(2),
        "missing archive must be reported as a non-success status: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json(&output);
    assert_eq!(report["schema"], SCHEMA);
    assert_eq!(report["status"], "missing");
    assert_eq!(report["database"]["present"], false);
    assert!(report["database"]["page_count"].is_null());
    assert!(report["database"]["reason"].is_string());
    assert!(report["files"]["main"]["bytes"].is_null());
    assert!(report["files"]["main"]["reason"].is_string());
    assert!(report["footprint"]["raw_allocation_bytes"].is_null());
    assert!(report["footprint"]["raw_allocation_reason"].is_string());
    assert!(report["footprint"]["physical_savings_bytes"].is_null());
    assert!(report["protected"]["known_protected_bytes"].is_null());
    assert!(report["protected"]["reason"].is_string());
    assert!(report["human"]["raw_allocation"].is_null());
    assert!(!missing.exists());
    assert!(!sidecar(&missing, "-wal").exists());
    assert!(!sidecar(&missing, "-shm").exists());
    assert_eq!(entries(&scratch.root), entries_before);
    assert!(!scratch.home.exists());
    assert!(!scratch.state.exists());
    assert_temp_clean(&scratch);

    // Human output follows the same missing-archive contract.
    let human = run_storage(&scratch, &["status", "--db", path(&missing)]);
    assert_eq!(human.status.code(), Some(2));
    let human = String::from_utf8(human.stdout).unwrap();
    assert!(human.contains("missing"));
    assert!(!missing.exists());

    // Resolving the default path does not create the state directory or
    // history file when neither exists.
    let default_output = run_storage(&scratch, &["status", "--json"]);
    assert_eq!(default_output.status.code(), Some(2));
    let default_report = json(&default_output);
    assert_eq!(default_report["status"], "missing");
    assert!(!scratch.state.exists());
    assert!(!scratch.home.exists());
    let default_text = String::from_utf8_lossy(&default_output.stdout);
    assert!(!default_text.contains(path(&scratch.root)));
    assert!(!default_text.contains("history.sqlite"));

    // Positive control: an existing default history resolves and is reported
    // without discovery output, state creation or a writer lease.
    let state_dir = scratch.state.join("agenturm-rust");
    fs::create_dir_all(&state_dir).unwrap();
    let default_db = state_dir.join("history.sqlite");
    drop(Store::open(&default_db).unwrap());
    let lock = state_dir.join(".history.sqlite.agenturm-writer.lock");
    if lock.exists() {
        fs::remove_file(&lock).unwrap();
    }
    let ok = run_storage(&scratch, &["status", "--json"]);
    assert_eq!(
        ok.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let ok_report = json(&ok);
    assert_eq!(ok_report["status"], "ok");
    assert!(ok_report["files"]["main"]["bytes"].as_u64().unwrap() > 0);
    assert!(!lock.exists(), "status must not acquire a writer lease");
    for name in ["sources.json", "live-sources.json", ".cockpit-sources.json"] {
        assert!(
            !state_dir.join(name).exists(),
            "status must not create discovery config {name}"
        );
    }
    let ok_text = String::from_utf8_lossy(&ok.stdout);
    assert!(!ok_text.contains(path(&scratch.root)));
    assert!(!ok_text.contains(path(&default_db)));
    assert_temp_clean(&scratch);
}

#[test]
fn v2_b03_active() {
    let scratch = Scratch::new("active");
    let db = scratch.root.join("history.sqlite");
    let mut writer = Store::open_collector(&db).unwrap();
    let observations = (0..40)
        .map(|index| Observation {
            harness_id: ExtensionId::parse("harness.fixture").unwrap(),
            event_id: format!("active-event-{index}"),
            revision: 0,
            identity: ObservationIdentity::session("active-session"),
            observed_at_unix_ns: index + 1,
            kind: ObservationKind::Activity {
                category: format!("active-wal-row-{index}"),
            },
        })
        .collect::<Vec<_>>();
    writer
        .commit("harness.fixture", None, "cursor-active", &observations)
        .unwrap();

    let wal = sidecar(&db, "-wal");
    let shm = sidecar(&db, "-shm");
    assert!(wal.is_file(), "fixture must have an active WAL");
    assert!(shm.is_file(), "active WAL must have shared memory");
    let wal_before = fs::metadata(&wal).unwrap().len();
    let main_before = fs::metadata(&db).unwrap().len();
    let shm_before = fs::metadata(&shm).unwrap().len();
    assert!(wal_before > 0, "WAL must contain uncheckpointed frames");
    let wal_digest_before = digest(&wal);
    let caller_before = directory_snapshot(&scratch.root);

    let output = run_storage(&scratch, &["status", "--db", path(&db), "--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json(&output);
    assert_eq!(report["status"], "ok");
    assert_eq!(report["database"]["present"], true);
    assert_eq!(report["database"]["read_only"], true);
    assert_eq!(report["database"]["journal_mode"], "wal");
    assert_eq!(report["files"]["main"]["bytes"], main_before);
    assert_eq!(report["files"]["wal"]["bytes"], wal_before);
    assert_eq!(report["files"]["shm"]["bytes"], shm_before);
    assert_eq!(
        report["footprint"]["raw_allocation_bytes"],
        main_before + wal_before + shm_before
    );
    assert_eq!(
        report["footprint"]["wal_accounting"]["wal_bytes_in_raw_allocation"],
        true
    );
    assert_eq!(
        report["footprint"]["wal_accounting"]["wal_frames_in_sqlite_page_count"],
        true
    );
    assert_eq!(
        report["footprint"]["wal_accounting"]["double_counted"],
        false
    );

    let page_count = report["database"]["page_count"].as_u64().unwrap();
    let page_size = report["database"]["page_size"].as_u64().unwrap();
    let page_bytes = report["database"]["sqlite_page_bytes"].as_u64().unwrap();
    assert_eq!(page_bytes, page_count * page_size);
    // SQLite page_count is active logical data including WAL frames; it must
    // not be added to the physical file total.
    assert!(page_bytes > main_before);
    assert_eq!(report["active_logical"]["includes_wal_frames"], true);
    assert_eq!(report["active_logical"]["sqlite_page_bytes"], page_bytes);
    assert_ne!(
        report["footprint"]["raw_allocation_bytes"],
        main_before + wal_before + shm_before + page_bytes
    );
    assert!(
        report["human"]["raw_allocation"]
            .as_str()
            .unwrap()
            .ends_with(" MiB")
    );

    // Reading status must not checkpoint, rewrite, or touch any caller file,
    // including the live WAL and SHM bytes and metadata.
    assert_eq!(fs::metadata(&wal).unwrap().len(), wal_before);
    assert_eq!(fs::metadata(&db).unwrap().len(), main_before);
    assert_eq!(digest(&wal), wal_digest_before);
    assert_eq!(directory_snapshot(&scratch.root), caller_before);
    assert_temp_clean(&scratch);

    // Repeating status is idempotent and still leaves the caller untouched.
    let repeated = json(&run_storage_ok(
        &scratch,
        &["status", "--db", path(&db), "--json"],
    ));
    assert_eq!(repeated, report);
    assert_eq!(directory_snapshot(&scratch.root), caller_before);
    assert_temp_clean(&scratch);

    // Positive control: the writer remains usable and its cursor is intact.
    writer
        .commit(
            "harness.fixture",
            Some("cursor-active"),
            "cursor-after-status",
            &[Observation {
                harness_id: ExtensionId::parse("harness.fixture").unwrap(),
                event_id: "after-status".into(),
                revision: 0,
                identity: ObservationIdentity::session("active-session"),
                observed_at_unix_ns: 100,
                kind: ObservationKind::SessionStarted,
            }],
        )
        .unwrap();
    assert_eq!(
        writer.source_cursor("harness.fixture").unwrap().as_deref(),
        Some("cursor-after-status")
    );

    let human = run_storage(&scratch, &["status", "--db", path(&db)]);
    assert_eq!(human.status.code(), Some(0));
    let human = String::from_utf8(human.stdout).unwrap();
    assert!(human.contains("MiB"));
    assert!(human.contains("wal"));
    assert_temp_clean(&scratch);
}

#[test]
fn v2_b03_legacy() {
    let scratch = Scratch::new("legacy");
    let db = scratch.root.join("legacy.sqlite");
    create_fixture(&db);
    {
        let connection = rusqlite::Connection::open(&db).unwrap();
        let count: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM agenturm_store_meta WHERE key = ?1",
                [STORAGE_PROFILE_METADATA_KEY],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 0, "legacy fixture has no profile metadata");
    }

    let legacy_before = directory_snapshot(&scratch.root);
    let report = json(&run_storage_ok(
        &scratch,
        &["status", "--db", path(&db), "--json"],
    ));
    assert_eq!(report["schema"], SCHEMA);
    assert_eq!(report["status"], "ok");
    assert_eq!(directory_snapshot(&scratch.root), legacy_before);
    assert_temp_clean(&scratch);
    let repeated = json(&run_storage_ok(
        &scratch,
        &["status", "--db", path(&db), "--json"],
    ));
    assert_eq!(repeated, report);
    assert_eq!(directory_snapshot(&scratch.root), legacy_before);
    assert_temp_clean(&scratch);
    let profile = &report["profile"];
    assert_eq!(profile["state"], "legacy_unmanaged");
    assert_eq!(profile["managed"], false);
    assert!(profile["profile"].is_null());
    assert_eq!(profile["version"], 1);
    assert!(profile["reason"].as_str().unwrap().contains("legacy"));
    for (name, value_field) in [
        ("max_bytes", "bytes"),
        ("operations", "age_ns"),
        ("telemetry", "age_ns"),
        ("host_detail", "age_ns"),
        ("summaries", "age_ns"),
        ("daily_totals", "age_ns"),
    ] {
        let limit = &profile["limits"][name];
        assert!(
            limit[value_field].is_null(),
            "legacy {name} must remain unlimited"
        );
        assert_eq!(limit["unlimited"], true, "legacy {name} unlimited");
        assert_eq!(limit["origin"], "legacy", "legacy {name} origin");
        assert!(
            limit["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("legacy")),
            "legacy {name} reason"
        );
    }
    for category in ["saved_tasks", "pinned_evidence"] {
        assert_eq!(
            profile["protected_categories"][category]["origin"],
            "protected"
        );
        assert_eq!(profile["protected_categories"][category]["unlimited"], true);
        assert!(profile["protected_categories"][category]["reason"].is_string());
    }
    let human =
        String::from_utf8(run_storage_ok(&scratch, &["status", "--db", path(&db)]).stdout).unwrap();
    assert!(human.contains("legacy"));
    assert!(human.contains("unlimited"));
    assert!(!human.contains("balanced"));
    assert!(!human.contains("lightweight"));
    assert_eq!(directory_snapshot(&scratch.root), legacy_before);
    assert_temp_clean(&scratch);

    // Positive control: selected profile metadata keeps its profile/origin
    // details distinct from unmanaged legacy history.
    let selected_db = scratch.root.join("selected.sqlite");
    create_fixture(&selected_db);
    {
        let connection = rusqlite::Connection::open(&selected_db).unwrap();
        connection
            .execute(
                "INSERT INTO agenturm_store_meta(key, value) VALUES (?1, ?2)",
                rusqlite::params![
                    STORAGE_PROFILE_METADATA_KEY,
                    StorageProfile::balanced().to_json().unwrap()
                ],
            )
            .unwrap();
    }
    let selected = json(&run_storage_ok(
        &scratch,
        &["status", "--db", path(&selected_db), "--json"],
    ));
    let profile = &selected["profile"];
    assert_eq!(profile["state"], "profile_selected");
    assert_eq!(profile["managed"], true);
    assert_eq!(profile["profile"], "balanced");
    assert!(profile["reason"].is_null());
    assert_eq!(
        profile["limits"]["max_bytes"]["bytes"],
        500 * 1024 * 1024u64
    );
    assert_eq!(profile["limits"]["max_bytes"]["mib"], "500.000 MiB");
    assert_eq!(profile["limits"]["max_bytes"]["origin"], "profile");
    assert_eq!(profile["limits"]["max_bytes"]["unlimited"], false);
    assert_eq!(
        profile["limits"]["operations"]["age_ns"],
        7u64 * 86_400 * 1_000_000_000
    );
    assert_eq!(profile["limits"]["operations"]["origin"], "profile");
    assert_eq!(profile["limits"]["operations"]["unlimited"], false);
    assert_eq!(
        profile["protected_categories"]["saved_tasks"]["origin"],
        "protected"
    );
}

#[test]
fn v2_b03_unknown() {
    let scratch = Scratch::new("unknown");
    let db = scratch.root.join("with-protected.sqlite");
    create_fixture(&db);
    let task = WorkspaceLedger::open(&db)
        .unwrap()
        .create_task(None, "Synthetic protected task", "Synthetic protected note")
        .unwrap();
    assert_eq!(task.id, 1);
    let sidecar_path = sidecar(&db, ".workspace.sqlite");
    assert!(sidecar_path.is_file());
    let workspace_bytes = workspace_group_bytes(&db);
    assert!(workspace_bytes > 0);

    let report = json(&run_storage_ok(
        &scratch,
        &["status", "--db", path(&db), "--json"],
    ));
    assert_eq!(report["status"], "ok");
    assert_temp_clean(&scratch);
    let protected = &report["protected"];
    assert_eq!(
        protected["components"]["saved_tasks"]["bytes"],
        workspace_bytes
    );
    assert_eq!(protected["known_protected_bytes"], workspace_bytes);
    assert_eq!(protected["complete"], false);
    assert!(
        protected["coverage_reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("pin"))
    );
    assert!(protected["components"]["pinned_evidence"]["bytes"].is_null());
    assert!(
        protected["components"]["pinned_evidence"]["reason"]
            .as_str()
            .is_some_and(|reason| !reason.is_empty())
    );
    assert_eq!(protected["subset_of_physical_total"], true);
    assert_eq!(report["coverage"]["protected"]["complete"], false);
    assert!(report["coverage"]["protected"]["reason"].is_string());

    // Deleted observations leave reusable pages, but status never reports
    // guaranteed reclaimable bytes or runs an unbounded dbstat scan.
    let free_db = scratch.root.join("reusable.sqlite");
    {
        let mut store = Store::open(&free_db).unwrap();
        let observations = (0..600)
            .map(|index| Observation {
                harness_id: ExtensionId::parse("harness.fixture").unwrap(),
                event_id: format!("free-event-{index:04}"),
                revision: 0,
                identity: ObservationIdentity::session("free-session"),
                observed_at_unix_ns: index + 1,
                kind: ObservationKind::Activity {
                    category: "synthetic reusable page row".into(),
                },
            })
            .collect::<Vec<_>>();
        store
            .commit("harness.fixture", None, "cursor-free", &observations)
            .unwrap();
    }
    {
        let connection = rusqlite::Connection::open(&free_db).unwrap();
        connection
            .execute("DELETE FROM agenturm_observations", [])
            .unwrap();
    }
    let free_report = json(&run_storage_ok(
        &scratch,
        &["status", "--db", path(&free_db), "--json"],
    ));
    assert_eq!(free_report["status"], "ok");
    assert_temp_clean(&scratch);
    let free_pages = free_report["database"]["free_pages"].as_u64().unwrap();
    let page_size = free_report["database"]["page_size"].as_u64().unwrap();
    assert!(free_pages > 0, "fixture must create reusable pages");
    assert_eq!(free_report["active_logical"]["reusable_pages"], free_pages);
    assert_eq!(
        free_report["footprint"]["free_page_bytes"],
        free_pages * page_size
    );
    assert_eq!(
        free_report["active_logical"]["reusable_page_bytes"],
        free_pages * page_size
    );
    assert!(free_report["footprint"]["physical_savings_bytes"].is_null());
    assert!(
        free_report["footprint"]["physical_savings_reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("reusable"))
    );
    assert!(
        free_report["human"]["reusable_pages"]
            .as_str()
            .is_some_and(|value| value.ends_with(" MiB"))
    );
    let logical = &free_report["coverage"]["logical"];
    assert_eq!(logical["dbstat_requested"], false);
    assert_eq!(logical["dbstat_scanned"], false);
    assert!(
        logical["dbstat_reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("dbstat"))
    );

    // Unknown sidecar metadata is null with a reason, never zero or a
    // silently smaller physical total.
    let unknown_db = scratch.root.join("unknown.sqlite");
    create_fixture(&unknown_db);
    fs::create_dir(sidecar(&unknown_db, ".workspace.sqlite")).unwrap();
    let unknown = json(&run_storage_ok(
        &scratch,
        &["status", "--db", path(&unknown_db), "--json"],
    ));
    assert_eq!(unknown["status"], "ok");
    let sidecar = &unknown["files"]["sidecars"]["workspace_ledger"];
    assert_eq!(sidecar["present"], true);
    assert!(sidecar["bytes"].is_null());
    assert!(sidecar["allocated_bytes"].is_null());
    assert!(
        sidecar["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("not a regular file"))
    );
    assert!(unknown["footprint"]["raw_allocation_bytes"].is_null());
    assert!(unknown["footprint"]["raw_allocation_reason"].is_string());
    assert_eq!(unknown["coverage"]["physical"]["complete"], false);
    assert!(
        unknown["coverage"]["physical"]["unknown_files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|label| label == "workspace_ledger")
    );
    let protected = &unknown["protected"];
    assert!(protected["known_protected_bytes"].is_null());
    assert!(protected["reason"].is_string());
    assert!(protected["components"]["saved_tasks"]["bytes"].is_null());
    assert!(protected["components"]["saved_tasks"]["reason"].is_string());
    assert!(unknown["human"]["raw_allocation"].is_null());
    assert!(unknown["human"]["known_protected"].is_null());
    assert_temp_clean(&scratch);
}

#[test]
fn v2_b03_wal_only() {
    let scratch = Scratch::new("wal-only");
    let caller = scratch.root.join("caller");
    let db = caller.join("history.sqlite");
    create_wal_only_fixture(&scratch, &caller, &db);
    let main_len = fs::metadata(&db).unwrap().len();
    let wal_len = fs::metadata(sidecar(&db, "-wal")).unwrap().len();
    assert_eq!(
        entries(&caller),
        vec!["history.sqlite".to_owned(), "history.sqlite-wal".to_owned()]
    );
    assert!(!sidecar(&db, "-shm").exists());
    let caller_before = directory_snapshot(&caller);

    let report = json(&run_storage_ok(
        &scratch,
        &["status", "--db", path(&db), "--json"],
    ));
    assert_eq!(report["status"], "ok");
    assert_eq!(report["database"]["journal_mode"], "wal");
    assert_eq!(report["files"]["main"]["bytes"], main_len);
    assert_eq!(report["files"]["wal"]["bytes"], wal_len);
    assert_eq!(report["files"]["shm"]["present"], false);
    assert_eq!(report["files"]["shm"]["bytes"], 0);
    assert_eq!(
        report["footprint"]["raw_allocation_bytes"],
        main_len + wal_len
    );
    assert_eq!(
        report["footprint"]["wal_accounting"]["wal_bytes_in_raw_allocation"],
        true
    );
    assert_eq!(
        report["footprint"]["wal_accounting"]["wal_frames_in_sqlite_page_count"],
        true
    );
    let page_bytes = report["database"]["sqlite_page_bytes"].as_u64().unwrap();
    assert!(
        page_bytes > main_len,
        "WAL frames must be visible logically"
    );
    assert!(!sidecar(&db, "-shm").exists(), "status must not create SHM");
    assert_eq!(directory_snapshot(&caller), caller_before);
    assert_temp_clean(&scratch);

    let repeated = json(&run_storage_ok(
        &scratch,
        &["status", "--db", path(&db), "--json"],
    ));
    assert_eq!(repeated, report);
    assert!(!sidecar(&db, "-shm").exists());
    assert_eq!(directory_snapshot(&caller), caller_before);
    assert_temp_clean(&scratch);
}

#[test]
fn v2_b03_clean_wal() {
    let scratch = Scratch::new("clean-wal");
    let caller = scratch.root.join("caller");
    fs::create_dir(&caller).unwrap();
    let db = caller.join("history.sqlite");
    create_fixture(&db);
    remove_writer_lock(&db);
    for suffix in ["-wal", "-shm"] {
        let path = sidecar(&db, suffix);
        if path.exists() {
            fs::remove_file(path).unwrap();
        }
    }
    assert_eq!(entries(&caller), vec!["history.sqlite".to_owned()]);
    let main_len = fs::metadata(&db).unwrap().len();
    let caller_before = directory_snapshot(&caller);

    let first = json(&run_storage_ok(
        &scratch,
        &["status", "--db", path(&db), "--json"],
    ));
    assert_eq!(first["status"], "ok");
    assert_eq!(first["files"]["main"]["bytes"], main_len);
    assert_eq!(first["files"]["wal"]["present"], false);
    assert_eq!(first["files"]["wal"]["bytes"], 0);
    assert_eq!(first["files"]["shm"]["present"], false);
    assert_eq!(first["files"]["shm"]["bytes"], 0);
    assert_eq!(first["footprint"]["raw_allocation_bytes"], main_len);
    assert!(
        first["human"]["raw_allocation"]
            .as_str()
            .unwrap()
            .ends_with(" MiB")
    );
    assert_eq!(entries(&caller), vec!["history.sqlite".to_owned()]);
    assert!(!sidecar(&db, "-wal").exists());
    assert!(!sidecar(&db, "-shm").exists());
    assert_eq!(directory_snapshot(&caller), caller_before);
    assert_temp_clean(&scratch);

    let second = json(&run_storage_ok(
        &scratch,
        &["status", "--db", path(&db), "--json"],
    ));
    assert_eq!(second, first, "clean WAL status must be idempotent");
    assert_eq!(entries(&caller), vec!["history.sqlite".to_owned()]);
    assert!(!sidecar(&db, "-wal").exists());
    assert!(!sidecar(&db, "-shm").exists());
    assert_eq!(directory_snapshot(&caller), caller_before);
    assert_temp_clean(&scratch);
}

#[cfg(unix)]
#[test]
fn v2_b03_readonly_dir() {
    use std::os::unix::fs::PermissionsExt;

    let scratch = Scratch::new("readonly");
    let caller = scratch.root.join("caller");
    let db = caller.join("history.sqlite");
    create_wal_only_fixture(&scratch, &caller, &db);
    let wal = sidecar(&db, "-wal");
    let main_len = fs::metadata(&db).unwrap().len();
    let wal_len = fs::metadata(&wal).unwrap().len();
    assert!(!sidecar(&db, "-shm").exists());

    let mut restore = RestorePermissions::default();
    restore.record(&db);
    restore.record(&wal);
    restore.record(&caller);
    fs::set_permissions(&db, fs::Permissions::from_mode(0o444)).unwrap();
    fs::set_permissions(&wal, fs::Permissions::from_mode(0o444)).unwrap();
    fs::set_permissions(&caller, fs::Permissions::from_mode(0o555)).unwrap();
    assert_eq!(entry_mode(&fs::metadata(&caller).unwrap()), 0o555);
    let caller_before = directory_snapshot(&caller);

    let report = json(&run_storage_ok(
        &scratch,
        &["status", "--db", path(&db), "--json"],
    ));
    assert_eq!(report["status"], "ok");
    assert_eq!(report["files"]["main"]["bytes"], main_len);
    assert_eq!(report["files"]["wal"]["bytes"], wal_len);
    assert_eq!(report["files"]["shm"]["present"], false);
    assert_eq!(report["files"]["shm"]["bytes"], 0);
    assert_eq!(
        report["footprint"]["raw_allocation_bytes"],
        main_len + wal_len
    );
    assert_eq!(report["database"]["journal_mode"], "wal");
    assert!(report["database"]["page_count"].as_u64().unwrap() > 0);
    assert_eq!(entry_mode(&fs::metadata(&caller).unwrap()), 0o555);
    assert!(!sidecar(&db, "-shm").exists());
    assert_eq!(directory_snapshot(&caller), caller_before);
    assert_temp_clean(&scratch);

    let repeated = json(&run_storage_ok(
        &scratch,
        &["status", "--db", path(&db), "--json"],
    ));
    assert_eq!(repeated, report);
    assert_eq!(entry_mode(&fs::metadata(&caller).unwrap()), 0o555);
    assert!(!sidecar(&db, "-shm").exists());
    assert_eq!(directory_snapshot(&caller), caller_before);
    assert_temp_clean(&scratch);
    drop(restore);
}

#[test]
fn v2_b03_private() {
    const PATH_SENTINEL: &str = "SENTINEL-PATH-7f31";
    const ID_SENTINEL: &str = "SENTINEL-ID-9a42";
    const CONTENT_SENTINEL: &str = "SENTINEL-CONTENT-c8d3";

    let scratch = Scratch::new(&format!("private-{PATH_SENTINEL}"));
    let db = scratch.root.join(format!("{PATH_SENTINEL}.sqlite"));
    {
        let mut store = Store::open(&db).unwrap();
        store
            .commit(
                "harness.fixture",
                None,
                "cursor-private",
                &[Observation {
                    harness_id: ExtensionId::parse("harness.fixture").unwrap(),
                    event_id: format!("{ID_SENTINEL}-event"),
                    revision: 0,
                    identity: ObservationIdentity::session(format!("{ID_SENTINEL}-session")),
                    observed_at_unix_ns: 10,
                    kind: ObservationKind::Activity {
                        category: CONTENT_SENTINEL.into(),
                    },
                }],
            )
            .unwrap();
    }
    let sidecar_path = sidecar(&db, ".workspace.sqlite");
    let sidecar_content = format!("{CONTENT_SENTINEL}-sidecar-{ID_SENTINEL}");
    fs::write(&sidecar_path, sidecar_content.as_bytes()).unwrap();
    let sidecar_len = fs::metadata(&sidecar_path).unwrap().len();

    // Positive control: the synthetic fixture actually retains the private
    // identifiers and payload in its database and sidecar files.
    let mut fixture_has_id = false;
    for candidate in [db.clone(), sidecar(&db, "-wal")] {
        if let Ok(bytes) = fs::read(&candidate)
            && bytes
                .windows(ID_SENTINEL.len())
                .any(|window| window == ID_SENTINEL.as_bytes())
        {
            fixture_has_id = true;
        }
    }
    assert!(
        fixture_has_id,
        "fixture must store the synthetic identifier"
    );
    assert!(
        fs::read(&sidecar_path)
            .unwrap()
            .windows(CONTENT_SENTINEL.len())
            .any(|window| window == CONTENT_SENTINEL.as_bytes())
    );
    let caller_before = directory_snapshot(&scratch.root);

    let json_output = run_storage(&scratch, &["status", "--db", path(&db), "--json"]);
    assert_eq!(
        json_output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&json_output.stderr)
    );
    let json_text = String::from_utf8(json_output.stdout).unwrap();
    let json_stderr = String::from_utf8(json_output.stderr).unwrap();
    let json_combined = format!("{json_text}{json_stderr}");
    let report: Value = serde_json::from_str(&json_text).unwrap();
    assert_eq!(report["schema"], SCHEMA);
    assert_eq!(report["status"], "ok");
    assert_eq!(
        report["files"]["sidecars"]["workspace_ledger"]["bytes"],
        sidecar_len
    );
    assert!(json_text.contains("workspace_ledger"));
    assert!(json_text.contains("MiB"));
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
            !json_combined.contains(secret),
            "status JSON leaked private value {secret:?}"
        );
    }
    assert_eq!(directory_snapshot(&scratch.root), caller_before);
    assert_temp_clean(&scratch);

    let human = run_storage(&scratch, &["status", "--db", path(&db)]);
    assert_eq!(human.status.code(), Some(0));
    let human_text = String::from_utf8(human.stdout).unwrap();
    let human_stderr = String::from_utf8(human.stderr).unwrap();
    let human_combined = format!("{human_text}{human_stderr}");
    assert!(human_text.contains("MiB"));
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
            !human_combined.contains(secret),
            "status human output leaked private value {secret:?}"
        );
    }
    assert_eq!(directory_snapshot(&scratch.root), caller_before);
    assert_temp_clean(&scratch);
}

#[test]
fn v2_f03_preferences_survive_process_restarts_and_preset_resets_override() {
    const MIB: u64 = 1024 * 1024;
    let scratch = Scratch::new("f03-restarts");
    let db = scratch.root.join("preferences.sqlite");

    // Each helper invocation spawns a new CLI process. A preset replaces the
    // prior saved preset and clears its old size override.
    run_storage_ok(
        &scratch,
        &[
            "configure",
            "--profile",
            "balanced",
            "--max-size-mib",
            "250",
            "--db",
            path(&db),
        ],
    );
    let balanced = json(&run_storage_ok(
        &scratch,
        &["status", "--db", path(&db), "--json"],
    ));
    assert_eq!(
        balanced["saved_preferences"]["effective_limits"]["max_bytes"]["value"],
        250 * MIB
    );
    assert_eq!(
        balanced["saved_preferences"]["effective_limits"]["max_bytes"]["origin"],
        "override"
    );
    assert_eq!(balanced["saved_budget"]["advisory"], true);
    assert_eq!(balanced["saved_budget"]["state"], "valid");
    assert_eq!(balanced["saved_budget"]["profile"], "balanced");
    assert_eq!(balanced["saved_budget"]["max_bytes"], 250 * MIB);
    assert_eq!(
        balanced["saved_budget"]["pressure"]["measured_bytes"],
        balanced["footprint"]["raw_allocation_bytes"]
    );
    assert_eq!(
        balanced["saved_budget"]["pressure"]["budget_bytes"],
        250 * MIB
    );
    assert_eq!(balanced["saved_budget"]["pressure"]["level"], "normal");
    assert_eq!(balanced["saved_budget"]["pressure"]["overage_bytes"], 0);
    let human = String::from_utf8(run_storage_ok(&scratch, &["status", "--db", path(&db)]).stdout)
        .expect("human status output");
    assert!(
        human.contains("Saved budget (advisory): pressure normal"),
        "{human}"
    );
    assert!(
        human.contains("Active policy above is independent of saved preferences."),
        "{human}"
    );

    run_storage_ok(
        &scratch,
        &["configure", "--profile", "lightweight", "--db", path(&db)],
    );
    let lightweight = json(&run_storage_ok(
        &scratch,
        &["status", "--db", path(&db), "--json"],
    ));
    assert_eq!(lightweight["saved_preferences"]["profile"], "lightweight");
    assert_eq!(
        lightweight["saved_preferences"]["effective_limits"]["max_bytes"]["value"],
        100 * MIB
    );
    assert_eq!(
        lightweight["saved_preferences"]["effective_limits"]["max_bytes"]["origin"],
        "profile"
    );
    assert_eq!(lightweight["active_policy"]["managed"], false);
    assert_eq!(
        lightweight["active_policy"]["limits"]["max_bytes"]["unlimited"],
        true
    );
    assert_eq!(lightweight["saved_budget"]["max_bytes"], 100 * MIB);
    assert_eq!(
        lightweight["saved_budget"]["pressure"]["budget_bytes"],
        100 * MIB
    );
    assert_eq!(lightweight["saved_budget"]["pressure"]["level"], "normal");

    run_storage_ok(
        &scratch,
        &[
            "configure",
            "--profile",
            "observatory",
            "--max-size-mib",
            "42",
            "--db",
            path(&db),
        ],
    );
    let observatory_override = json(&run_storage_ok(
        &scratch,
        &["status", "--db", path(&db), "--json"],
    ));
    assert_eq!(
        observatory_override["saved_preferences"]["profile"],
        "observatory"
    );
    assert_eq!(
        observatory_override["saved_preferences"]["effective_limits"]["max_bytes"]["value"],
        42 * MIB
    );
    assert_eq!(
        observatory_override["saved_preferences"]["effective_limits"]["max_bytes"]["origin"],
        "override"
    );

    // An override-only command keeps the last preset rather than resetting it.
    run_storage_ok(
        &scratch,
        &["configure", "--max-size-mib", "77", "--db", path(&db)],
    );
    let override_only = json(&run_storage_ok(
        &scratch,
        &["status", "--db", path(&db), "--json"],
    ));
    assert_eq!(override_only["saved_preferences"]["profile"], "observatory");
    assert_eq!(
        override_only["saved_preferences"]["effective_limits"]["max_bytes"]["value"],
        77 * MIB
    );
    assert_eq!(override_only["active_policy"]["managed"], false);
    assert_eq!(
        override_only["active_policy"]["limits"]["max_bytes"]["unlimited"],
        true
    );
}

#[test]
fn v2_g07_saved_budget_cli_restart_rejection_and_preview_are_safe() {
    const MIB: u64 = 1024 * 1024;
    let scratch = Scratch::new("g07-saved-budget");
    let db = scratch.root.join("history.sqlite");
    let control_db = scratch.root.join("control.sqlite");
    drop(Store::open(&db).expect("synthetic legacy history"));
    drop(Store::open(&control_db).expect("matched control history"));

    run_storage_ok(
        &scratch,
        &[
            "configure",
            "--profile",
            "balanced",
            "--max-size-mib",
            "250",
            "--db",
            path(&db),
        ],
    );
    let status = json(&run_storage_ok(
        &scratch,
        &["status", "--db", path(&db), "--json"],
    ));
    assert_eq!(status["saved_budget"]["state"], "valid");
    assert_eq!(status["saved_budget"]["profile"], "balanced");
    assert_eq!(status["saved_budget"]["max_bytes"], 250 * MIB);
    assert_eq!(
        status["saved_budget"]["pressure"]["measured_bytes"],
        status["footprint"]["raw_allocation_bytes"]
    );
    assert_eq!(
        status["saved_budget"]["pressure"]["budget_bytes"],
        250 * MIB
    );
    assert_eq!(status["active_policy"]["managed"], false);
    assert_eq!(
        status["active_policy"]["limits"]["max_bytes"]["unlimited"],
        true
    );

    // A rejected value does not replace the previously saved preference.
    let rejected = run_storage(
        &scratch,
        &["configure", "--max-size-mib", "0", "--db", path(&db)],
    );
    assert_eq!(rejected.status.code(), Some(2));
    let after_rejection = json(&run_storage_ok(
        &scratch,
        &["status", "--db", path(&db), "--json"],
    ));
    assert_eq!(after_rejection["saved_budget"]["max_bytes"], 250 * MIB);
    assert_eq!(after_rejection["saved_budget"]["profile"], "balanced");

    // Preview is read-only and does not change the stored preference or files.
    let before_preview = directory_snapshot(&scratch.root);
    let preview = run_storage_ok(
        &scratch,
        &["cleanup", "--dry-run", "--db", path(&db), "--json"],
    );
    let preview = json(&preview);
    assert_eq!(preview["dry_run"], true);
    assert_eq!(directory_snapshot(&scratch.root), before_preview);
    let control_preview = json(&run_storage_ok(
        &scratch,
        &["cleanup", "--dry-run", "--db", path(&control_db), "--json"],
    ));
    for field in ["policy", "categories", "logical_estimate", "protected"] {
        assert_eq!(
            preview[field], control_preview[field],
            "saved preference changed cleanup preview field {field}"
        );
    }
    let final_status = json(&run_storage_ok(
        &scratch,
        &["status", "--db", path(&db), "--json"],
    ));
    assert_eq!(final_status["saved_budget"]["max_bytes"], 250 * MIB);
    assert_eq!(final_status["active_policy"]["managed"], false);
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
            "agenturm-storage-status-{label}-{}-{sequence}",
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
        "storage status failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "invalid storage status JSON ({error}): stdout={:?} stderr={:?}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn create_fixture(db: &Path) {
    let mut store = Store::open(db).unwrap();
    store
        .commit(
            "harness.fixture",
            None,
            "cursor-fixture",
            &[Observation {
                harness_id: ExtensionId::parse("harness.fixture").unwrap(),
                event_id: "fixture-event".into(),
                revision: 0,
                identity: ObservationIdentity::session("fixture-session"),
                observed_at_unix_ns: 1,
                kind: ObservationKind::SessionStarted,
            }],
        )
        .unwrap();
}

fn sidecar(db: &Path, suffix: &str) -> PathBuf {
    let mut path = db.as_os_str().to_os_string();
    path.push(suffix);
    PathBuf::from(path)
}

fn workspace_group_bytes(db: &Path) -> u64 {
    [
        ".workspace.sqlite",
        ".workspace.sqlite-wal",
        ".workspace.sqlite-shm",
        ".workspace.sqlite-journal",
    ]
    .into_iter()
    .filter_map(|suffix| fs::metadata(sidecar(db, suffix)).ok())
    .map(|metadata| metadata.len())
    .sum()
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
        "private snapshot temporary directory was not cleaned up"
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
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o777
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        0
    }
}

fn create_wal_only_fixture(scratch: &Scratch, caller: &Path, db: &Path) {
    let source_dir = scratch.root.join("wal-source");
    let _ = fs::remove_dir_all(&source_dir);
    fs::create_dir(&source_dir).unwrap();
    let source_db = source_dir.join("history.sqlite");
    let mut writer = Store::open_collector(&source_db).unwrap();
    let observations = (0..40)
        .map(|index| Observation {
            harness_id: ExtensionId::parse("harness.fixture").unwrap(),
            event_id: format!("wal-only-event-{index}"),
            revision: 0,
            identity: ObservationIdentity::session("wal-only-session"),
            observed_at_unix_ns: index + 1,
            kind: ObservationKind::Activity {
                category: format!("wal-only-row-{index}"),
            },
        })
        .collect::<Vec<_>>();
    writer
        .commit("harness.fixture", None, "cursor-wal-only", &observations)
        .unwrap();
    let source_wal = sidecar(&source_db, "-wal");
    assert!(source_wal.is_file(), "source fixture must have a WAL");
    assert!(sidecar(&source_db, "-shm").is_file());
    fs::create_dir_all(caller).unwrap();
    fs::copy(&source_db, db).unwrap();
    fs::copy(&source_wal, sidecar(db, "-wal")).unwrap();
    drop(writer);
    assert!(!sidecar(db, "-shm").exists());
}

fn remove_writer_lock(db: &Path) {
    let lock = db.parent().unwrap().join(format!(
        ".{}.agenturm-writer.lock",
        db.file_name().unwrap().to_string_lossy()
    ));
    if lock.exists() {
        fs::remove_file(lock).unwrap();
    }
}

#[cfg(unix)]
#[derive(Default)]
struct RestorePermissions {
    entries: Vec<(PathBuf, u32)>,
}

#[cfg(unix)]
impl RestorePermissions {
    fn record(&mut self, path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(path).unwrap().permissions().mode() & 0o777;
        self.entries.push((path.to_path_buf(), mode));
    }
}

#[cfg(unix)]
impl Drop for RestorePermissions {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        for (path, mode) in &self.entries {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(*mode));
        }
    }
}

fn digest(path: &Path) -> Vec<u8> {
    fs::read(path).unwrap()
}

fn path(value: &Path) -> &str {
    value.to_str().unwrap()
}
