//! Only explicit session_v2 metadata; never query message/part bodies for a title.
use super::{Cursor, MAX_WAL_BYTES, fingerprint, preflight_header, wire_id};
use agenturm_roster_api::{
    LabelRead, Labels, OwnerEventLookup, Reader, Registration, SessionLabel,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::fmt::Write as _;
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
use std::path::Path;

pub const SESSION_LABELS: Reader = Reader {
    format: "opencode-session-v2/1",
    default_plugin: "example.rust-opencode-harness",
    read: |request| read(request, &mut |_, _| false).unwrap_or_default(),
    companions_current: Some(|path, raw| committed(path, raw).is_some()),
};

pub const SESSION_ROSTER: Registration = Registration {
    reader: SESSION_LABELS,
    witnessed: Some(|request, admitted| read(request, admitted).unwrap_or_default()),
};

fn committed(path: &Path, raw: &str) -> Option<(Cursor, bool)> {
    let cursor = Cursor::parse(raw).ok()??;
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar = path.as_os_str().to_owned();
        sidecar.push(suffix);
        match std::fs::symlink_metadata(sidecar) {
            Ok(m)
                if m.is_file()
                    && m.nlink() == 1
                    && m.len() <= MAX_WAL_BYTES
                    && (suffix != "-journal" || m.len() == 0) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return None,
        }
    }
    let (epoch, signature) = fingerprint(path).ok()?;
    if cursor.epoch != epoch {
        return None;
    }
    // The epoch binds the same database file. A changed signature only means
    // the database grew or advanced after collection; explicit session titles
    // read by exact ID from that same file remain valid, provided retained
    // history still proves the exact session.
    let stale = cursor.signature != signature
        && cursor.signature != super::failure_projection_signature(&signature);
    Some((cursor, stale))
}

fn read(request: LabelRead<'_>, admitted: &mut OwnerEventLookup<'_>) -> Option<Labels> {
    let (cursor, stale) = committed(request.path, request.cursor)?;
    let visited = match cursor.phase {
        'd' => cursor.session_max,
        's' => cursor.rowid.min(cursor.session_max),
        'm' | 'p' => 0,
        _ => return None,
    };
    if cursor.session_max == 0 && !stale {
        return None;
    }
    preflight_header(request.path, request.file).ok()?;
    let mut uri = String::from("file:");
    for byte in request.path.as_os_str().as_bytes() {
        write!(uri, "%{byte:02X}").ok()?;
    }
    uri.push_str("?mode=ro&readonly_shm=1");
    let db = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .ok()?;
    db.busy_timeout(std::time::Duration::from_millis(50)).ok()?;
    db.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; PRAGMA temp_store=MEMORY; BEGIN",
    )
    .ok()?;
    db.query_row(
        "SELECT 1 FROM pragma_table_list WHERE schema='main' AND type='table' AND name='session_v2'",
        [], |_| Ok(()),
    ).optional().ok()??;
    let mut stmt = db
        .prepare("SELECT name,pk,hidden FROM pragma_table_xinfo('session_v2','main') LIMIT 129")
        .ok()?;
    let mut rows = stmt.query([]).ok()?;
    let (mut indexed, mut title, mut directory) = (false, false, false);
    let mut count = 0;
    while let Some(row) = rows.next().ok()? {
        count += 1;
        if count > 128 {
            return None;
        }
        let name: String = row.get(0).ok()?;
        let pk: u32 = row.get(1).ok()?;
        if pk > 0 && (name != "id" || pk != 1) {
            return None;
        }
        if row.get::<_, u32>(2).ok()? == 0 {
            indexed |= name == "id" && pk == 1;
            title |= name == "title";
            directory |= name == "directory";
        }
    }
    if !indexed || !(title || directory) {
        return None;
    }
    let field = |available, name| {
        if available {
            format!(
                "CASE WHEN typeof({name})='text' AND length(CAST({name} AS BLOB)) BETWEEN 1 AND 4096 THEN {name} END"
            )
        } else {
            String::from("NULL")
        }
    };
    let select_sql = |bound: bool| {
        format!(
            "SELECT {},{},time_updated FROM main.session_v2 WHERE id=?1 AND CAST(id AS BLOB)=CAST(?1 AS BLOB){}",
            field(title, "title"),
            field(directory, "directory"),
            if bound {
                " AND rowid BETWEEN 1 AND ?2"
            } else {
                ""
            },
        )
    };
    let mut select = db.prepare(&select_sql(true)).ok()?;
    let mut select_current = db.prepare(&select_sql(false)).ok()?;
    let mut labels = Labels::new();
    for (id, worker) in request.owners {
        if worker.is_some() {
            continue;
        }
        if *request.byte_budget < 8192 {
            break;
        }
        // A rescan visits every message/part before the session table. An older
        // admission of this exact session-level event from the SAME database epoch
        // proves membership even while the new sweep is still processing messages.
        // The title itself must still come from the current committed DB/WAL image.
        let bound = if stale {
            // The database advanced after collection. The retained-history proof
            // for this exact session is what authorizes its explicit current title;
            // the old row boundary is no longer meaningful.
            admitted(id, &wire_id(&cursor.epoch, "session", id, id, "lifecycle")).then_some(None)
        } else if visited < cursor.session_max
            && cursor.proofs
            && admitted(id, &wire_id(&cursor.epoch, "session", id, id, "lifecycle"))
        {
            Some(Some(cursor.session_max))
        } else {
            Some(Some(visited))
        };
        let Some(bound) = bound else {
            continue;
        };
        if bound == Some(0) {
            continue;
        }
        let label = match bound {
            Some(bound) => select.query_row(params![id, bound], |row| {
                Ok(SessionLabel {
                    title: row.get(0)?,
                    workspace: row.get(1)?,
                    partial_title: false,
                    updated_at_unix_ns: row
                        .get::<_, Option<i64>>(2)?
                        .and_then(|ms| u64::try_from(ms).ok())
                        .and_then(|ms| ms.checked_mul(1_000_000)),
                })
            }),
            None => select_current.query_row(params![id], |row| {
                Ok(SessionLabel {
                    title: row.get(0)?,
                    workspace: row.get(1)?,
                    partial_title: false,
                    updated_at_unix_ns: row
                        .get::<_, Option<i64>>(2)?
                        .and_then(|ms| u64::try_from(ms).ok())
                        .and_then(|ms| ms.checked_mul(1_000_000)),
                })
            }),
        };
        if let Some(label) = label.optional().ok()? {
            *request.byte_budget -= (label.title.as_deref().map_or(0, str::len)
                + label.workspace.as_deref().map_or(0, str::len))
                as u64;
            labels.insert(id.clone(), label);
        }
    }
    Some(labels)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_roster_api::{LabelRead, Labels};
    use rusqlite::Connection;
    use std::collections::{BTreeMap, BTreeSet};
    use std::ffi::OsString;
    use std::fs::{self, File};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "agenturm-opencode-roster-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&root).unwrap();
            // On Darwin the system temp directory arrives through /var, a
            // symlink to /private/var. Resolve the trusted test root once so
            // descriptor-relative no-follow opens work; production checks stay
            // unchanged and deliberately linked fixtures stay linked.
            Self(root.canonicalize().unwrap())
        }

        fn path(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }

        fn files(&self) -> BTreeMap<OsString, Vec<u8>> {
            fs::read_dir(&self.0)
                .unwrap()
                .map(|entry| {
                    let path = entry.unwrap().path();
                    (
                        path.file_name().unwrap().to_owned(),
                        fs::read(&path).unwrap(),
                    )
                })
                .collect()
        }

        fn names(&self) -> BTreeSet<OsString> {
            fs::read_dir(&self.0)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn create_schema(db: &Connection) {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../test-support/fixtures/native_review/opencode-2.2.5.synthetic.json"
        )))
        .unwrap();
        for statement in fixture["schema"].as_array().unwrap() {
            db.execute_batch(statement.as_str().unwrap()).unwrap();
        }
    }

    fn insert_session(
        db: &Connection,
        id: &str,
        title: Option<&str>,
        directory: &str,
        updated_ms: i64,
    ) {
        db.execute(
            "INSERT INTO session_v2
             (id,project_id,slug,directory,title,version,time_created,time_updated)
             VALUES (?1,'fixture',?1,?2,?3,'2.2.5',?4,?4)",
            params![id, directory, title, updated_ms],
        )
        .unwrap();
    }

    fn cursor(epoch: &str, signature: &str, session_max: i64) -> String {
        format!(
            "oc5:{epoch}:{signature}:{}:1:d:0:0:0:{session_max}:0:0:{session_max}",
            "0".repeat(64)
        )
    }

    fn owners(id: &str, worker: Option<&str>) -> BTreeMap<String, Option<String>> {
        BTreeMap::from([(id.to_owned(), worker.map(str::to_owned))])
    }

    fn witnessed_read(
        path: &Path,
        cursor: &str,
        owners: &BTreeMap<String, Option<String>>,
        mut admit: impl FnMut(&str, &str) -> bool,
    ) -> Labels {
        let mut file = File::open(path).unwrap();
        let mut budget = u64::MAX;
        (SESSION_ROSTER.witnessed.unwrap())(
            LabelRead {
                path,
                file: &mut file,
                cursor,
                owners,
                byte_budget: &mut budget,
            },
            &mut admit,
        )
    }

    fn plain_read(path: &Path, cursor: &str, owners: &BTreeMap<String, Option<String>>) -> Labels {
        let mut file = File::open(path).unwrap();
        let mut budget = u64::MAX;
        (SESSION_ROSTER.reader.read)(LabelRead {
            path,
            file: &mut file,
            cursor,
            owners,
            byte_budget: &mut budget,
        })
    }

    #[test]
    fn clean_database_labels_explicit_metadata_without_mutating_files() {
        let scratch = Scratch::new();
        let path = scratch.path("opencode.db");
        {
            let db = Connection::open(&path).unwrap();
            create_schema(&db);
            insert_session(
                &db,
                "ses_clean",
                Some("Clean explicit title"),
                "/work/clean",
                1_794_650_400_080,
            );
            insert_session(
                &db,
                "ses_untitled",
                None,
                "/work/untitled",
                1_794_650_400_081,
            );
            insert_session(&db, "ses_empty", Some(""), "/work/empty", 1_794_650_400_082);
            insert_session(
                &db,
                "ses_blob",
                Some("temporary"),
                "/work/blob",
                1_794_650_400_083,
            );
            db.execute(
                "UPDATE session_v2 SET title=CAST('not text' AS BLOB) WHERE id='ses_blob'",
                [],
            )
            .unwrap();
            db.execute(
                "INSERT INTO session_message VALUES
                 ('msg_body','ses_clean','user',1,1,1,?1)",
                [r#"{"title":"Message body title must not be read"}"#],
            )
            .unwrap();
            db.execute(
                "INSERT INTO session_part VALUES
                 ('msg_body','ses_clean',0,'text',NULL,1,1,?1)",
                [r#"{"type":"text","text":"Part body title must not be read"}"#],
            )
            .unwrap();
        }
        let before = scratch.files();
        let (epoch, signature) = super::fingerprint(&path).unwrap();
        let cursor = cursor(&epoch, &signature, 4);
        let owners = BTreeMap::from([
            ("ses_clean".to_owned(), None),
            ("ses_untitled".to_owned(), None),
            ("ses_empty".to_owned(), None),
            ("ses_blob".to_owned(), None),
        ]);
        let labels = witnessed_read(&path, &cursor, &owners, |_, _| {
            panic!("unchanged committed database must not require a witness")
        });
        let clean = &labels["ses_clean"];
        assert_eq!(clean.title.as_deref(), Some("Clean explicit title"));
        assert_eq!(clean.workspace.as_deref(), Some("/work/clean"));
        assert_eq!(clean.updated_at_unix_ns, Some(1_794_650_400_080_000_000));
        assert!(!clean.partial_title);
        assert_eq!(labels["ses_untitled"].title, None);
        assert_eq!(
            labels["ses_untitled"].workspace.as_deref(),
            Some("/work/untitled")
        );
        assert_eq!(labels["ses_empty"].title, None);
        assert_eq!(labels["ses_blob"].title, None);
        assert!(labels.values().all(|label| {
            label
                .title
                .as_deref()
                .is_none_or(|title| !title.contains("body title must not be read"))
        }));
        assert_eq!(
            plain_read(&path, &cursor, &owners)["ses_clean"]
                .title
                .as_deref(),
            Some("Clean explicit title")
        );
        assert_eq!(scratch.files(), before);
        assert!(SESSION_LABELS.companions_current.unwrap()(&path, &cursor));
    }

    #[test]
    fn advanced_database_still_labels_an_admitted_session_by_exact_id() {
        let scratch = Scratch::new();
        let path = scratch.path("opencode.db");
        let db = Connection::open(&path).unwrap();
        create_schema(&db);
        insert_session(
            &db,
            "ses_title",
            Some("Traces navigation responsiveness"),
            "/work/agenturm",
            1,
        );
        let (epoch, signature) = super::fingerprint(&path).unwrap();
        let cursor = cursor(&epoch, &signature, 1);
        // OpenCode rewrites its database after the ingestion cursor was saved.
        db.execute(
            "UPDATE session_v2 SET title='Uncommitted changes on main'",
            [],
        )
        .unwrap();
        drop(db);

        let owners = owners("ses_title", None);
        let labels = witnessed_read(&path, &cursor, &owners, |id, event| {
            id == "ses_title"
                && event == wire_id(&epoch, "session", "ses_title", "ses_title", "lifecycle")
        });
        assert_eq!(
            labels["ses_title"].title.as_deref(),
            Some("Uncommitted changes on main")
        );
        // Without retained-history proof for this exact session, the current
        // title is not borrowed across unknown native rows.
        assert!(witnessed_read(&path, &cursor, &owners, |_, _| false).is_empty());
        assert!(plain_read(&path, &cursor, &owners).is_empty());
    }

    #[test]
    fn advanced_wal_requires_exact_owner_witness_and_preserves_files() {
        let scratch = Scratch::new();
        let path = scratch.path("opencode.db");
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
            .unwrap();
        create_schema(&writer);
        insert_session(&writer, "ses_wal", Some("Before advance"), "/work/wal", 100);
        insert_session(
            &writer,
            "ses_other",
            Some("Other session"),
            "/work/other",
            100,
        );

        let (epoch, signature) = super::fingerprint(&path).unwrap();
        let old_cursor = cursor(&epoch, &signature, 2);
        let wal = scratch.path("opencode.db-wal");
        assert!(wal.is_file() && scratch.path("opencode.db-shm").is_file());
        let names = scratch.names();
        let main_before = fs::read(&path).unwrap();
        let wal_before = fs::read(&wal).unwrap();
        let clean = witnessed_read(&path, &old_cursor, &owners("ses_wal", None), |_, _| {
            panic!("matching committed WAL signature must not require a witness")
        });
        assert_eq!(clean["ses_wal"].title.as_deref(), Some("Before advance"));
        assert_eq!(scratch.names(), names);
        assert_eq!(fs::read(&path).unwrap(), main_before);
        assert_eq!(fs::read(&wal).unwrap(), wal_before);

        writer
            .execute(
                "UPDATE session_v2 SET title='Advanced WAL title',
                   directory='/work/wal-advanced', time_updated=200
                 WHERE id='ses_wal'",
                [],
            )
            .unwrap();
        let (advanced_epoch, advanced_signature) = super::fingerprint(&path).unwrap();
        assert_eq!(advanced_epoch, epoch);
        assert_ne!(advanced_signature, signature);
        // The update lives only in the live WAL image, not the main database.
        assert_eq!(fs::read(&path).unwrap(), main_before);
        assert!(!String::from_utf8_lossy(&fs::read(&path).unwrap()).contains("Advanced WAL title"));
        assert_ne!(fs::read(&wal).unwrap(), wal_before);

        let expected = wire_id(&epoch, "session", "ses_wal", "ses_wal", "lifecycle");
        let mut calls = Vec::new();
        let labels = witnessed_read(
            &path,
            &old_cursor,
            &owners("ses_wal", None),
            |session, event| {
                calls.push((session.to_owned(), event.to_owned()));
                session == "ses_wal" && event == expected
            },
        );
        assert_eq!(calls, vec![("ses_wal".to_owned(), expected.clone())]);
        assert_eq!(
            labels["ses_wal"].title.as_deref(),
            Some("Advanced WAL title")
        );
        assert_eq!(
            labels["ses_wal"].workspace.as_deref(),
            Some("/work/wal-advanced")
        );
        assert_eq!(labels["ses_wal"].updated_at_unix_ns, Some(200_000_000));

        // The exact owner must be witnessed; another session on the same
        // source is refused even when the database epoch matches.
        let both = BTreeMap::from([("ses_other".to_owned(), None), ("ses_wal".to_owned(), None)]);
        let exact = witnessed_read(&path, &old_cursor, &both, |session, event| {
            session == "ses_wal" && event == expected
        });
        assert_eq!(exact.keys().collect::<Vec<_>>(), vec!["ses_wal"]);
        // Missing witness or a mismatched event leaves the label absent.
        assert!(
            witnessed_read(&path, &old_cursor, &owners("ses_wal", None), |_, _| false).is_empty()
        );
        assert!(
            witnessed_read(&path, &old_cursor, &owners("ses_wal", None), |_, event| {
                event == "wrong-event"
            })
            .is_empty()
        );
        // The plain reader cannot borrow an advanced title without proof.
        assert!(plain_read(&path, &old_cursor, &owners("ses_wal", None)).is_empty());
        assert!(SESSION_LABELS.companions_current.unwrap()(
            &path,
            &old_cursor
        ));

        let advanced_main = fs::read(&path).unwrap();
        let advanced_wal = fs::read(&wal).unwrap();
        let advanced_names = scratch.names();
        assert_eq!(
            witnessed_read(
                &path,
                &old_cursor,
                &owners("ses_wal", None),
                |session, event| { session == "ses_wal" && event == expected }
            )["ses_wal"]
                .title
                .as_deref(),
            Some("Advanced WAL title")
        );
        assert_eq!(scratch.names(), advanced_names);
        assert_eq!(fs::read(&path).unwrap(), advanced_main);
        assert_eq!(fs::read(&wal).unwrap(), advanced_wal);
    }

    #[test]
    fn replaced_database_with_same_session_id_is_rejected_by_epoch() {
        let scratch = Scratch::new();
        let path = scratch.path("opencode.db");
        {
            let original = Connection::open(&path).unwrap();
            create_schema(&original);
            insert_session(
                &original,
                "ses_same",
                Some("Original database title"),
                "/work/original",
                100,
            );
        }
        let (epoch, signature) = super::fingerprint(&path).unwrap();
        let old_cursor = cursor(&epoch, &signature, 1);
        let owners = owners("ses_same", None);
        assert_eq!(
            witnessed_read(&path, &old_cursor, &owners, |_, _| {
                panic!("unchanged original database")
            })["ses_same"]
                .title
                .as_deref(),
            Some("Original database title")
        );

        let replacement_path = scratch.path("replacement.db");
        {
            let replacement = Connection::open(&replacement_path).unwrap();
            create_schema(&replacement);
            insert_session(
                &replacement,
                "ses_same",
                Some("Replacement database title"),
                "/work/replacement",
                200,
            );
        }
        fs::rename(&replacement_path, &path).unwrap();
        let (new_epoch, new_signature) = super::fingerprint(&path).unwrap();
        assert_ne!(new_epoch, epoch);
        assert_ne!(new_signature, signature);
        assert!(
            witnessed_read(&path, &old_cursor, &owners, |_, _| true).is_empty(),
            "a replacement database must not inherit labels for the same session ID"
        );
        assert!(!SESSION_LABELS.companions_current.unwrap()(
            &path,
            &old_cursor
        ));
        let new_cursor = cursor(&new_epoch, &new_signature, 1);
        assert_eq!(
            witnessed_read(&path, &new_cursor, &owners, |_, _| {
                panic!("fresh cursor for the replacement")
            })["ses_same"]
                .title
                .as_deref(),
            Some("Replacement database title")
        );
    }

    #[test]
    fn unsafe_sidecars_and_linked_paths_are_rejected() {
        let scratch = Scratch::new();
        let path = scratch.path("opencode.db");
        {
            let db = Connection::open(&path).unwrap();
            create_schema(&db);
            insert_session(
                &db,
                "ses_sidecar",
                Some("Safe explicit title"),
                "/work/sidecar",
                100,
            );
        }
        let (epoch, signature) = super::fingerprint(&path).unwrap();
        let cursor = cursor(&epoch, &signature, 1);
        let owners = owners("ses_sidecar", None);
        let baseline = || witnessed_read(&path, &cursor, &owners, |_, _| true);
        assert_eq!(
            baseline()["ses_sidecar"].title.as_deref(),
            Some("Safe explicit title")
        );

        let external = scratch.path("external-sidecar");
        fs::write(&external, b"external").unwrap();
        let wal = scratch.path("opencode.db-wal");
        let shm = scratch.path("opencode.db-shm");
        let journal = scratch.path("opencode.db-journal");

        fs::hard_link(&external, &wal).unwrap();
        assert!(baseline().is_empty());
        assert!(!SESSION_LABELS.companions_current.unwrap()(&path, &cursor));
        fs::remove_file(&wal).unwrap();
        assert_eq!(
            baseline()["ses_sidecar"].title.as_deref(),
            Some("Safe explicit title")
        );

        std::os::unix::fs::symlink(&external, &wal).unwrap();
        assert!(baseline().is_empty());
        fs::remove_file(&wal).unwrap();

        fs::hard_link(&external, &shm).unwrap();
        assert!(baseline().is_empty());
        fs::remove_file(&shm).unwrap();

        std::os::unix::fs::symlink(&external, &shm).unwrap();
        assert!(baseline().is_empty());
        fs::remove_file(&shm).unwrap();

        fs::write(&journal, b"live journal").unwrap();
        assert!(baseline().is_empty());
        fs::remove_file(&journal).unwrap();
        assert_eq!(
            baseline()["ses_sidecar"].title.as_deref(),
            Some("Safe explicit title")
        );

        let wal_file = File::create(&wal).unwrap();
        wal_file.set_len(MAX_WAL_BYTES + 1).unwrap();
        drop(wal_file);
        assert!(baseline().is_empty());
        fs::remove_file(&wal).unwrap();

        fs::create_dir(&wal).unwrap();
        assert!(baseline().is_empty());
        fs::remove_dir(&wal).unwrap();

        let linked = scratch.path("linked.db");
        std::os::unix::fs::symlink(&path, &linked).unwrap();
        assert!(witnessed_read(&linked, &cursor, &owners, |_, _| true).is_empty());
        fs::remove_file(&linked).unwrap();

        let hardlinked = scratch.path("hardlinked.db");
        fs::hard_link(&path, &hardlinked).unwrap();
        assert!(baseline().is_empty());
        assert!(!SESSION_LABELS.companions_current.unwrap()(&path, &cursor));
        assert!(witnessed_read(&hardlinked, &cursor, &owners, |_, _| true).is_empty());
        fs::remove_file(&hardlinked).unwrap();
        assert_eq!(
            baseline()["ses_sidecar"].title.as_deref(),
            Some("Safe explicit title")
        );
    }

    #[test]
    fn wrong_worker_and_busy_reads_yield_no_labels_without_mutation() {
        let scratch = Scratch::new();
        let path = scratch.path("opencode.db");
        {
            let db = Connection::open(&path).unwrap();
            create_schema(&db);
            insert_session(
                &db,
                "ses_worker",
                Some("Worker scoped title"),
                "/work/worker",
                100,
            );
        }
        let (epoch, signature) = super::fingerprint(&path).unwrap();
        let cursor = cursor(&epoch, &signature, 1);
        let wrong = owners("ses_worker", Some("worker-1"));
        let mut called = false;
        let labels = witnessed_read(&path, &cursor, &wrong, |_, _| {
            called = true;
            true
        });
        assert!(labels.is_empty());
        assert!(
            !called,
            "worker-scoped owner must not consult session-level witness"
        );
        assert!(plain_read(&path, &cursor, &wrong).is_empty());

        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch("PRAGMA busy_timeout=0; BEGIN EXCLUSIVE;")
            .unwrap();
        let before = scratch.files();
        let started = Instant::now();
        let busy = witnessed_read(&path, &cursor, &owners("ses_worker", None), |_, _| true);
        let elapsed = started.elapsed();
        assert!(busy.is_empty(), "locked database must yield no label");
        assert!(
            elapsed < Duration::from_secs(2),
            "busy read must be bounded: {elapsed:?}"
        );
        assert_eq!(scratch.files(), before);
        writer.execute_batch("ROLLBACK").unwrap();
        drop(writer);
        let after = witnessed_read(&path, &cursor, &owners("ses_worker", None), |_, _| {
            panic!("unlocked unchanged database")
        });
        assert_eq!(
            after["ses_worker"].title.as_deref(),
            Some("Worker scoped title")
        );
    }
}
