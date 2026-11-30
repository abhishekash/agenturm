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

fn committed(path: &Path, raw: &str) -> Option<Cursor> {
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
    (cursor.epoch == epoch
        && (cursor.signature == signature
            || cursor.signature == super::failure_projection_signature(&signature)))
    .then_some(cursor)
}

fn read(request: LabelRead<'_>, admitted: &mut OwnerEventLookup<'_>) -> Option<Labels> {
    let cursor = committed(request.path, request.cursor)?;
    let visited = match cursor.phase {
        'd' => cursor.session_max,
        's' => cursor.rowid.min(cursor.session_max),
        'm' | 'p' => 0,
        _ => return None,
    };
    if cursor.session_max == 0 {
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
    let sql = format!(
        "SELECT {},{} FROM main.session_v2 WHERE id=?1 AND CAST(id AS BLOB)=CAST(?1 AS BLOB) AND rowid BETWEEN 1 AND ?2",
        field(title, "title"),
        field(directory, "directory")
    );
    let mut select = db.prepare(&sql).ok()?;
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
        let bound = if visited < cursor.session_max
            && cursor.proofs
            && admitted(id, &wire_id(&cursor.epoch, "session", id, id, "lifecycle"))
        {
            cursor.session_max
        } else {
            visited
        };
        if bound == 0 {
            continue;
        }
        if let Some(label) = select
            .query_row(params![id, bound], |row| {
                Ok(SessionLabel {
                    title: row.get(0)?,
                    workspace: row.get(1)?,
                    partial_title: false,
                })
            })
            .optional()
            .ok()?
        {
            *request.byte_budget -= (label.title.as_deref().map_or(0, str::len)
                + label.workspace.as_deref().map_or(0, str::len))
                as u64;
            labels.insert(id.clone(), label);
        }
    }
    Some(labels)
}
