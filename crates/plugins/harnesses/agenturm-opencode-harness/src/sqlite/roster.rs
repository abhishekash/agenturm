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
    use agenturm_roster_api::LabelRead;
    use rusqlite::Connection;
    use std::collections::BTreeMap;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn advanced_database_still_labels_an_admitted_session_by_exact_id() {
        let directory = std::env::temp_dir().join(format!(
            "agenturm-opencode-roster-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&directory).unwrap();
        struct Scratch(std::path::PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                fs::remove_dir_all(&self.0).unwrap();
            }
        }
        let scratch = Scratch(directory);
        let path = scratch.0.join("opencode.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE session_v2(id TEXT PRIMARY KEY, title TEXT, directory TEXT,
               time_created INTEGER, time_updated INTEGER);
             INSERT INTO session_v2 VALUES('ses_title','Traces navigation responsiveness',
               '/work/agenturm',1,1);",
        )
        .unwrap();
        let (epoch, signature) = super::fingerprint(&path).unwrap();
        let cursor = format!(
            "oc5:{epoch}:{signature}:{}:1:d:0:0:0:1:0:0:1",
            "0".repeat(64)
        );
        // OpenCode rewrites its database after the ingestion cursor was saved.
        db.execute(
            "UPDATE session_v2 SET title='Uncommitted changes on main'",
            [],
        )
        .unwrap();
        drop(db);

        let read = |admit: bool| {
            let owners = BTreeMap::from([("ses_title".to_owned(), None)]);
            let mut file = fs::File::open(&path).unwrap();
            let mut budget = u64::MAX;
            (SESSION_ROSTER.witnessed.unwrap())(
                LabelRead {
                    path: &path,
                    file: &mut file,
                    cursor: &cursor,
                    owners: &owners,
                    byte_budget: &mut budget,
                },
                &mut |id, _| admit && id == "ses_title",
            )
        };

        assert_eq!(
            read(true)["ses_title"].title.as_deref(),
            Some("Uncommitted changes on main")
        );
        // Without retained-history proof for this exact session, the current
        // title is not borrowed across unknown native rows.
        assert!(read(false).is_empty());
    }
}
