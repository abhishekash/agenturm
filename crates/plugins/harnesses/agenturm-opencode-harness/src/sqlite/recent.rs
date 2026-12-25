//! A checkpoint tracks native session progress independently of roster order.
//! Legacy offsets describe whole-database sweeps and are never resumed here.

use super::*;
use agenturm_protocol::observation::{
    BACKFILL_MAX_AGE, BACKFILL_SESSION_LIMIT, BackfillPhase, BackfillProgress, BackfillState,
};

const RECENT_MS: i64 = BACKFILL_MAX_AGE.as_millis() as i64;
const CHECKPOINT_SLOTS: usize = 11;
const PROOF_LIMIT: usize = 3;
const POSITION_WIDTH: usize = 45;

#[derive(Clone, Copy)]
struct Position {
    key: u64,
    updated: i64,
    rowid: i64,
    phase: u8,
}

const METADATA: u8 = 0;
const MESSAGES: u8 = 1;
const PARTS: u8 = 2;
const DONE: u8 = 3;
const DIRTY: u8 = 4;

pub(super) struct Checkpoint {
    epoch: String,
    revision: u32,
    positions: Vec<Position>,
    patches: bool,
}

impl Checkpoint {
    pub(super) fn parse(raw: &str) -> Result<Self> {
        let mut fields = raw.split(':');
        let (Some("oc6"), Some(epoch), Some(revision), Some(mode), Some(positions)) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            return Err(invalid("invalid OpenCode recent checkpoint"));
        };
        let revision = revision.parse()?;
        let proofs: Vec<_> = fields.collect();
        if !valid_digest(epoch)
            || revision > i32::MAX as u32
            || !matches!(mode, "p" | "l")
            || positions.len() > CHECKPOINT_SLOTS * POSITION_WIDTH
            || !positions.len().is_multiple_of(POSITION_WIDTH)
            || !positions.bytes().all(|byte| byte.is_ascii_hexdigit())
            || proofs.len() > PROOF_LIMIT
            || proofs.iter().any(|proof| !valid_digest(proof))
        {
            return Err(invalid("invalid OpenCode recent checkpoint"));
        }
        let mut slots = Vec::new();
        for offset in (0..positions.len()).step_by(POSITION_WIDTH) {
            let item = &positions[offset..offset + POSITION_WIDTH];
            let entry = Position {
                key: u64::from_str_radix(&item[..16], 16)?,
                updated: i64::from_str_radix(&item[16..28], 16)?,
                rowid: i64::from_str_radix(&item[28..44], 16)?,
                phase: item.as_bytes()[44].wrapping_sub(b'0'),
            };
            if !matches!(entry.phase, 0..=3 | 5..=6)
                || slots.iter().any(|prior: &Position| prior.key == entry.key)
            {
                return Err(invalid("invalid OpenCode recent position"));
            }
            slots.push(entry);
        }
        Ok(Self {
            epoch: epoch.to_owned(),
            revision,
            positions: slots,
            patches: mode == "p",
        })
    }

    fn encode(&self, proofs: &[String]) -> String {
        use std::fmt::Write as _;
        let mut raw = format!(
            "oc6:{}:{}:{}:",
            self.epoch,
            self.revision,
            if self.patches { "p" } else { "l" }
        );
        for position in &self.positions {
            write!(
                raw,
                "{:016x}{:012x}{:016x}{}",
                position.key, position.updated, position.rowid, position.phase
            )
            .expect("writing to a string cannot fail");
        }
        for proof in proofs {
            write!(raw, ":{proof}").expect("writing to a string cannot fail");
        }
        debug_assert!(raw.len() <= agenturm_source_process::MAX_CURSOR_BYTES);
        raw
    }

    pub(super) fn projection(&self) -> Cursor {
        Cursor {
            legacy: false,
            turns: true,
            proofs: true,
            patches: self.patches,
            epoch: self.epoch.clone(),
            signature: String::new(),
            identities: String::new(),
            revision: self.revision,
            phase: 'd',
            rowid: 0,
            message_max: i64::MAX,
            part_max: 0,
            session_max: 0,
            message_count: 0,
            part_count: 0,
            session_count: 0,
        }
    }
}

struct Session {
    id: String,
    rowid: i64,
    updated: i64,
    key: u64,
}

fn select(db: &Connection, cutoff: i64) -> Result<Vec<Session>> {
    let mut statement = db.prepare(
        "SELECT id, rowid, time_updated FROM session_v2
         WHERE time_updated >= ?1 AND typeof(time_updated) = 'integer'
           AND time_updated <= 9223372036854 AND typeof(id) = 'text'
           AND length(CAST(id AS BLOB)) BETWEEN 1 AND 256
         ORDER BY time_updated DESC, id COLLATE BINARY ASC LIMIT ?2",
    )?;
    Ok(statement
        .query_map(params![cutoff, BACKFILL_SESSION_LIMIT], |row| {
            let id: String = row.get(0)?;
            let rowid: i64 = row.get(1)?;
            let updated: i64 = row.get(2)?;
            let mut hash = Sha256::new();
            hash.update(rowid.to_be_bytes());
            hash.update(id.as_bytes());
            let key =
                u64::from_be_bytes(hash.finalize()[..8].try_into().expect("fixed digest width"));
            Ok(Session {
                id,
                rowid,
                updated,
                key,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

fn row_after(db: &Connection, session: &str, position: Position) -> Result<Option<RowCoordinates>> {
    let sql = match position.phase & !DIRTY {
        MESSAGES => "SELECT rowid,seq,time_updated,length(CAST(data AS BLOB)),length(CAST(session_id AS BLOB)),length(CAST(id AS BLOB)),length(CAST(type AS BLOB))
                     FROM session_message WHERE session_id=?1 AND rowid>?2 ORDER BY rowid LIMIT 1",
        PARTS => "SELECT rowid,ordinal,time_updated,length(CAST(data AS BLOB)),length(CAST(session_id AS BLOB)),length(CAST(message_id AS BLOB)),length(CAST(type AS BLOB))
                  FROM session_part WHERE session_id=?1 AND rowid>?2 ORDER BY rowid LIMIT 1",
        _ => return Err(invalid("invalid detail phase")),
    };
    Ok(db
        .prepare_cached(sql)?
        .query_row(params![session, position.rowid], |r| {
            Ok((
                r.get(0)?,
                r.get::<_, Option<i64>>(1)?.unwrap_or(-1),
                r.get::<_, Option<i64>>(2)?.unwrap_or(-1),
                r.get::<_, Option<i64>>(3)?.unwrap_or(-1),
                r.get::<_, Option<i64>>(4)?.unwrap_or(0),
                r.get::<_, Option<i64>>(5)?.unwrap_or(0),
                r.get::<_, Option<i64>>(6)?.unwrap_or(0),
            ))
        })
        .optional()?)
}

pub(super) fn poll(
    path: &Path,
    source_id: &str,
    raw_cursor: &str,
    max_records: usize,
    max_bytes: usize,
    native_costs: bool,
) -> Result<Value> {
    let (epoch, _) = match fingerprint(path) {
        Ok(value) => value,
        Err(error)
            if raw_cursor.is_empty()
                && error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
        {
            return Ok(batch(source_id, raw_cursor, &[]));
        }
        Err(_) => return Err(invalid("OpenCode source unavailable")),
    };
    let previous = if raw_cursor.starts_with("oc6:") {
        Some(Checkpoint::parse(raw_cursor)?)
    } else {
        None
    };
    let legacy = if previous.is_none() {
        Cursor::parse(raw_cursor)?
    } else {
        None
    };
    let last_revision = previous
        .as_ref()
        .map(|cursor| cursor.revision)
        .or_else(|| legacy.as_ref().map(|cursor| cursor.revision));
    let replaced = previous
        .as_ref()
        .map(|cursor| cursor.epoch.as_str())
        .or_else(|| legacy.as_ref().map(|cursor| cursor.epoch.as_str()))
        .is_some_and(|prior_epoch| prior_epoch != epoch);
    let old_positions = previous
        .as_ref()
        .filter(|cursor| cursor.epoch == epoch && cursor.patches == native_costs)
        .map_or(&[][..], |cursor| cursor.positions.as_slice());

    preflight_sidecars(path)?;
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(std::time::Duration::from_millis(250))?;
    db.execute_batch("PRAGMA query_only=ON; BEGIN")?;
    let columns = check_schema(&db)?;
    let now = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_millis(),
    )?;
    let sessions = select(&db, now.saturating_sub(RECENT_MS))?;
    let mut checkpoint = Checkpoint {
        epoch,
        revision: last_revision.unwrap_or_default(),
        positions: sessions
            .iter()
            .map(|session| {
                old_positions
                    .iter()
                    .find(|position| position.key == session.key)
                    .copied()
                    .unwrap_or(Position {
                        key: session.key,
                        updated: 0,
                        rowid: 0,
                        phase: METADATA,
                    })
            })
            .collect(),
        patches: native_costs,
    };
    // Preserve the most recently displaced session when the set turns over.
    // Dormant checkpoints are never polled.
    for position in old_positions {
        if checkpoint.positions.len() == CHECKPOINT_SLOTS {
            break;
        }
        if !checkpoint
            .positions
            .iter()
            .any(|current| current.key == position.key)
        {
            checkpoint.positions.push(*position);
        }
    }
    let mut projection = checkpoint.projection();
    projection.revision = last_revision.map_or(0, |revision| revision + 1);
    let mut records = Vec::new();
    if replaced {
        records.push(diagnostic(
            &checkpoint.epoch,
            "source",
            "",
            "replacement",
            projection.revision,
            "0",
            "possible_source_gap",
        ));
    }
    let mut proofs = Vec::new();
    let mut scanned = 0;
    let selected_sessions = sessions.len() as u8;
    let started_with_work = checkpoint.positions[..sessions.len()]
        .iter()
        .zip(&sessions)
        .any(|(position, session)| position.phase != DONE || position.updated != session.updated);

    // Publish each selected session before any historical rows. Metadata
    // refreshes here even when a session's detail cursor has more work.
    for (index, session) in sessions.iter().enumerate() {
        let position = checkpoint.positions[index];
        if position.phase != METADATA && position.updated == session.updated {
            continue;
        }
        let (facts, _) = project_row(
            &db,
            &projection,
            &columns,
            &session.id,
            's',
            (
                session.rowid,
                0,
                session.updated,
                0,
                session.id.len() as i64,
                session.id.len() as i64,
                1,
            ),
            native_costs,
        )?;
        let next = match position.phase {
            METADATA | DONE => Position {
                updated: session.updated,
                rowid: 0,
                phase: MESSAGES,
                ..position
            },
            _ => Position {
                updated: session.updated,
                phase: position.phase | DIRTY,
                ..position
            },
        };
        if !append(
            source_id,
            &checkpoint,
            &mut records,
            &proofs,
            facts,
            max_records,
            max_bytes,
        )? {
            return finish(
                db,
                path,
                source_id,
                checkpoint,
                projection.revision,
                records,
                &proofs,
                (selected_sessions, started_with_work),
                max_bytes,
            );
        }
        checkpoint.positions[index] = next;
    }

    'sessions: for (index, session) in sessions.iter().enumerate() {
        while scanned < MAX_SCAN_ROWS && proofs.len() < PROOF_LIMIT {
            let position = checkpoint.positions[index];
            if position.phase == DONE {
                break;
            }
            let Some(coordinates) = row_after(&db, &session.id, position)? else {
                let phase = if position.phase == PARTS | DIRTY {
                    MESSAGES
                } else {
                    position.phase + 1
                };
                checkpoint.positions[index] = Position {
                    phase,
                    rowid: 0,
                    ..position
                };
                continue;
            };
            let phase = if position.phase & !DIRTY == MESSAGES {
                'm'
            } else {
                'p'
            };
            let (facts, proof) = project_row(
                &db,
                &projection,
                &columns,
                &session.id,
                phase,
                coordinates,
                native_costs,
            )?;
            let proof_added = proof.is_some();
            proofs.extend(proof);
            if !append(
                source_id,
                &checkpoint,
                &mut records,
                &proofs,
                facts,
                max_records,
                max_bytes,
            )? {
                if proof_added {
                    proofs.pop();
                }
                break 'sessions;
            }
            checkpoint.positions[index].rowid = coordinates.0;
            scanned += 1;
        }
    }
    finish(
        db,
        path,
        source_id,
        checkpoint,
        projection.revision,
        records,
        &proofs,
        (selected_sessions, started_with_work),
        max_bytes,
    )
}

fn append(
    source_id: &str,
    checkpoint: &Checkpoint,
    records: &mut Vec<Value>,
    proofs: &[String],
    facts: Vec<Value>,
    max_records: usize,
    max_bytes: usize,
) -> Result<bool> {
    let before = records.len();
    records.extend(facts);
    let wire = serde_json::to_vec(&batch(source_id, &checkpoint.encode(proofs), records))?;
    if records.len() > max_records
        // The final envelope adds progress and can grow the revision field.
        || wire.len().saturating_add(128) > max_bytes
        || structural_tokens(&wire) + 32 > MAX_STRUCTURAL_TOKENS
    {
        records.truncate(before);
        if before == 0 {
            return Err(invalid("OpenCode row exceeds batch budget"));
        }
        return Ok(false);
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn finish(
    db: Connection,
    path: &Path,
    source_id: &str,
    mut checkpoint: Checkpoint,
    revision: u32,
    records: Vec<Value>,
    proofs: &[String],
    work: (u8, bool),
    max_bytes: usize,
) -> Result<Value> {
    db.execute_batch("COMMIT")?;
    if fingerprint(path)?.0 != checkpoint.epoch {
        return Err(invalid("OpenCode database path changed during poll"));
    }
    if !records.is_empty() {
        if revision > i32::MAX as u32 {
            return Err(invalid("OpenCode revision exhausted"));
        }
        checkpoint.revision = revision;
    }
    let (selected_sessions, started_with_work) = work;
    let phase = checkpoint.positions[..usize::from(selected_sessions)]
        .iter()
        .find_map(|position| match position.phase & !DIRTY {
            METADATA => Some(BackfillPhase::Sessions),
            MESSAGES => Some(BackfillPhase::Messages),
            PARTS => Some(BackfillPhase::Parts),
            _ => None,
        });
    let state = if phase.is_some() {
        BackfillState::Running
    } else if started_with_work {
        BackfillState::Completed
    } else {
        BackfillState::Idle
    };
    let mut result = batch(source_id, &checkpoint.encode(proofs), &records);
    result["backfill"] = serde_json::to_value(BackfillProgress {
        state,
        phase,
        selected_sessions,
    })?;
    let wire = serde_json::to_vec(&result)?;
    if wire.len() > max_bytes || structural_tokens(&wire) > MAX_STRUCTURAL_TOKENS {
        return Err(invalid("OpenCode batch budget exceeded"));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn native_selection_precedes_detail_and_ignores_outside_sessions() {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let now = stamp.as_millis() as i64;
        let root = std::env::temp_dir().join(format!(
            "agenturm-recent-fixture-{}-{}",
            std::process::id(),
            stamp.as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        struct Scratch(std::path::PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let scratch = Scratch(root);
        let path = scratch.0.join("fixture.db");
        let db = Connection::open(&path).unwrap();
        let fixture: Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../test-support/fixtures/native_review/opencode-2.2.5.synthetic.json"
        )))
        .unwrap();
        for statement in fixture["schema"].as_array().unwrap() {
            db.execute_batch(statement.as_str().unwrap()).unwrap();
        }
        let insert_session = |id: &str, updated: i64| {
            db.execute(
                "INSERT INTO session_v2(id,project_id,slug,directory,version,time_created,time_updated)
                 VALUES (?1,'fixture',?1,'/fixture','1',?2,?2)", params![id, updated],
            ).unwrap();
        };
        let add_messages = |id: &str, count: i64| {
            db.execute(
                "WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM seq WHERE n<?2)
                 INSERT INTO session_message SELECT ?1 || '-msg-' || n,?1,'user',n,?3,?3,'{}' FROM seq",
                params![id, count, now],
            ).unwrap();
        };
        insert_session("old", now - RECENT_MS - 1000);
        add_messages("old", 3500);
        for index in (0..12).rev() {
            let session = format!("ses_{index:02}");
            insert_session(&session, now);
            add_messages(&session, if index == 0 { 350 } else { 1 });
        }
        // Grow the file sparsely beyond the old ceiling without allocating a
        // gigabyte of test data. SQLite's logical page count is unchanged.
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(1024 * 1024 * 1024 + 4096)
            .unwrap();
        let (epoch, signature) = fingerprint(&path).unwrap();
        let legacy = format!(
            "oc5:{epoch}:{signature}:{}:14:m:1700:3512:0:13:3512:0:13",
            "0".repeat(64)
        );
        let page = |cursor| poll(&path, "fixture.source", cursor, 10, 64 * 1024, true).unwrap();
        let large_page = poll(&path, "fixture.source", &legacy, 256, 96 * 1024, true).unwrap();
        assert_eq!(large_page["backfill"]["state"], "running");
        assert!(large_page["records"].as_array().unwrap().len() > 10);
        let first = page(&legacy);
        let cursor = first["cursor"].as_str().unwrap();
        assert_eq!(first["backfill"]["state"], "running");
        assert_eq!(first["backfill"]["selected_sessions"], 10);
        let rows = first["records"].as_array().unwrap();
        assert_eq!(rows.len(), 10);
        for (index, record) in rows.iter().enumerate() {
            assert_eq!(record["kind"], "lifecycle");
            assert_eq!(record["identity"]["session_id"], format!("ses_{index:02}"));
            assert_eq!(record["revision"], 15);
        }

        let second = page(cursor);
        let checkpoint = Checkpoint::parse(second["cursor"].as_str().unwrap()).unwrap();
        let first_key = select(&db, now - RECENT_MS).unwrap()[0].key;
        let current = |checkpoint: &Checkpoint| {
            checkpoint
                .positions
                .iter()
                .find(|entry| entry.key == first_key)
                .unwrap()
                .rowid
        };
        assert!(current(&checkpoint) > 3500);
        db.execute(
            "UPDATE session_v2 SET time_updated=?1 WHERE id='old'",
            [now + 1],
        )
        .unwrap();
        let third = page(second["cursor"].as_str().unwrap());
        let next = Checkpoint::parse(third["cursor"].as_str().unwrap()).unwrap();
        assert_eq!(current(&next), current(&checkpoint));
        assert_eq!(third["records"][0]["identity"]["session_id"], "old");
        assert_eq!(third["records"][0]["revision"], 17);
        assert!(
            next.positions.len() > BACKFILL_SESSION_LIMIT,
            "keep a displaced checkpoint"
        );
        assert!(
            third["records"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["identity"]["session_id"] != "ses_09")
        );

        db.execute(
            "UPDATE session_v2 SET time_updated=1 WHERE id NOT IN ('old','ses_00')",
            [],
        )
        .unwrap();
        let fewer = page(third["cursor"].as_str().unwrap());
        assert_eq!(fewer["backfill"]["selected_sessions"], 2);
    }
}
