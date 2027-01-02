//! Bounded proof and extraction of one visible OpenCode assistant reply.
//!
//! Current OpenCode stores visible answer text in `session_part` rows with
//! `type='text'` and `data={"type":"text","text":"..."}`, ordered by
//! `ordinal`. Compatible sources may instead retain the older inline
//! `session_message.data.content` blocks or text-bearing rows in the optional
//! native `part` table; those are read only when no `session_part` row exists
//! for the selected message. Reasoning, tool payloads, system/context
//! envelopes, synthetic/ignored parts, progress finishes and earlier assistant
//! steps in the same turn are always excluded.
//!
//! A turn's visible reply is the visible text of the last assistant message
//! before the turn's next `idle` boundary (or the latest assistant message in
//! an incomplete turn). The reply is `complete` only when that following
//! `idle` row records a known outcome. Everything is read in one bounded,
//! read-only SQLite transaction and rechecked against the database/WAL stamp.

use super::*;

const ASSISTANT_SOURCE_CHANGED: &str =
    "OpenCode assistant reply source changed or no longer matches the committed checkpoint";
const ASSISTANT_SCHEMA_UNSUPPORTED: &str = "unsupported OpenCode schema for assistant reply proof";
const MAX_ASSISTANT_EVIDENCE: usize = 64;
const MAX_ASSISTANT_PARTS: usize = 256;
/// Maximum bytes returned in one verified reply prefix. Longer visible
/// replies are returned as a UTF-8-safe prefix and ending with `truncated =
/// true` and the exact full byte length, never silently omitted.
const MAX_ASSISTANT_TEXT_BYTES: usize = 16 * 1024;
/// Maximum bytes retained from the verified ending of a truncated reply.
const MAX_ASSISTANT_ENDING_BYTES: usize = 16 * 1024;
/// Maximum bytes accepted for one native message or visible part row.
const MAX_ASSISTANT_ROW_BYTES: i64 = 256 * 1024;
/// Maximum full visible reply accepted for exact proof. A reply above this
/// bound fails with an explicit proof-limit error instead of disappearing.
const MAX_ASSISTANT_PROOF_BYTES: usize = 256 * 1024;
const ASSISTANT_PROOF_PREFIX: &str = "oc7:";
const ASSISTANT_TEXT_SEPARATOR: &str = "\n\n";

/// Exact retained coordinates for one native assistant message. The optional
/// admission proof is the bounded SHA-256 commitment returned as
/// [`ProvenAssistantText::admitted_proof`]; it binds the exact message row,
/// timestamp, turn, revision and visible text.
pub struct AssistantTextEvidence<'a> {
    pub event_id: &'a str,
    pub turn_id: &'a str,
    pub revision: u32,
    pub observed_at_unix_ns: u64,
    pub admitted_proof: Option<&'a str>,
}

/// One proved visible final assistant reply. Hidden parts and intermediate
/// assistant steps never contribute to `text`.
pub struct ProvenAssistantText {
    pub event_id: String,
    pub text: String,
    pub turn_id: String,
    pub observed_at_unix_ns: u64,
    /// The selected message is the final assistant step of its turn.
    pub final_step: bool,
    /// A following `idle` boundary with a known outcome closed the turn.
    pub complete: bool,
    /// `text` is only a verified prefix of the full visible reply.
    pub truncated: bool,
    /// Verified UTF-8-safe ending excerpt when `truncated`; the exact tail of
    /// the full visible reply within the ending window.
    pub ending: Option<String>,
    /// Exact UTF-8 byte length of the full visible reply.
    pub full_bytes: usize,
    /// Byte bound applied to `text` (16 KiB).
    pub text_limit_bytes: usize,
    /// Exact `oc7:<sha256>` admission commitment for this reply.
    pub admitted_proof: String,
}

pub struct ProvenAssistantReplies {
    pub replies: BTreeMap<String, ProvenAssistantText>,
    pub stamp: PromptSourceStamp,
}

#[derive(Clone)]
struct Candidate {
    rowid: i64,
    native_id: String,
    seq: i64,
    updated: i64,
    kind: Option<String>,
}

struct IdleBoundary {
    seq: i64,
    complete: bool,
}

struct ExtractedText {
    /// Bounded verified prefix (at most `MAX_ASSISTANT_TEXT_BYTES`).
    text: String,
    /// Bounded verified suffix (at most `MAX_ASSISTANT_ENDING_BYTES`).
    ending: String,
    /// Exact byte length of the full visible reply including part separators.
    full_bytes: usize,
    binding_parts: Vec<String>,
}

fn keep_tail(value: &mut String, maximum: usize) {
    if value.len() <= maximum {
        return;
    }
    let mut start = value.len() - maximum;
    while !value.is_char_boundary(start) {
        start += 1;
    }
    value.drain(..start);
}

fn visible_part_text(raw: &Value) -> Result<Option<&str>> {
    let Some(kind) = raw.get("type").and_then(Value::as_str) else {
        return Ok(None);
    };
    if kind != "text" {
        return Ok(None);
    }
    if raw.get("synthetic").and_then(Value::as_bool) == Some(true)
        || raw.get("ignored").and_then(Value::as_bool) == Some(true)
    {
        return Ok(None);
    }
    let Some(text) = raw.get("text").and_then(Value::as_str) else {
        return Err(invalid("OpenCode assistant reply text part is malformed"));
    };
    if text.is_empty() {
        return Ok(None);
    }
    Ok(Some(text))
}

fn append_visible_text(extracted: &mut ExtractedText, text: &str, binding: String) -> Result<()> {
    let separator = usize::from(extracted.full_bytes > 0) * ASSISTANT_TEXT_SEPARATOR.len();
    let full_bytes = extracted
        .full_bytes
        .checked_add(separator)
        .and_then(|bytes| bytes.checked_add(text.len()))
        .ok_or_else(|| invalid("OpenCode assistant reply exceeds its 256 KiB proof limit"))?;
    if full_bytes > MAX_ASSISTANT_PROOF_BYTES {
        return Err(invalid(
            "OpenCode assistant reply exceeds its 256 KiB proof limit",
        ));
    }
    if extracted.text.len() < MAX_ASSISTANT_TEXT_BYTES {
        let remaining = MAX_ASSISTANT_TEXT_BYTES - extracted.text.len();
        if separator <= remaining {
            if separator > 0 {
                extracted.text.push_str(ASSISTANT_TEXT_SEPARATOR);
            }
            let room = MAX_ASSISTANT_TEXT_BYTES - extracted.text.len();
            let mut end = room.min(text.len());
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            extracted.text.push_str(&text[..end]);
        }
    }
    if text.len() >= MAX_ASSISTANT_ENDING_BYTES {
        let mut tail = text.to_owned();
        keep_tail(&mut tail, MAX_ASSISTANT_ENDING_BYTES);
        extracted.ending = tail;
    } else {
        if extracted.full_bytes > 0 {
            extracted.ending.push_str(ASSISTANT_TEXT_SEPARATOR);
        }
        extracted.ending.push_str(text);
        keep_tail(&mut extracted.ending, MAX_ASSISTANT_ENDING_BYTES);
    }
    extracted.full_bytes = full_bytes;
    extracted.binding_parts.push(binding);
    Ok(())
}

fn session_part_visible(
    db: &Connection,
    session: &str,
    message_id: &str,
) -> Result<Option<ExtractedText>> {
    let mut statement = db.prepare_cached(
        "SELECT ordinal, type, length(CAST(data AS BLOB)),
                CASE WHEN length(CAST(data AS BLOB))<=?3 THEN data END
         FROM session_part
         WHERE session_id=?1 AND message_id=?2
         ORDER BY ordinal, rowid
         LIMIT ?4",
    )?;
    let mut rows = statement.query(params![
        session,
        message_id,
        MAX_ASSISTANT_ROW_BYTES,
        MAX_ASSISTANT_PARTS as i64 + 1
    ])?;
    let mut present = false;
    let mut seen_ordinals = HashSet::new();
    let mut extracted = ExtractedText {
        text: String::new(),
        ending: String::new(),
        full_bytes: 0,
        binding_parts: Vec::new(),
    };
    while let Some(row) = rows.next()? {
        present = true;
        if seen_ordinals.len() >= MAX_ASSISTANT_PARTS {
            return Err(invalid("OpenCode assistant reply part limit exceeded"));
        }
        let ordinal: i64 = row.get(0)?;
        let kind: Option<String> = row.get(1)?;
        let size: Option<i64> = row.get(2)?;
        let data: Option<String> = row.get(3)?;
        if ordinal < 0 || !seen_ordinals.insert(ordinal) {
            return Err(invalid("OpenCode assistant reply part ordinal is invalid"));
        }
        if kind.as_deref() != Some("text") {
            continue;
        }
        if size.is_some_and(|size| size > MAX_ASSISTANT_ROW_BYTES) {
            return Err(invalid(
                "OpenCode assistant reply part is oversized: exceeds its 256 KiB proof limit",
            ));
        }
        let Some(data) = data else {
            return Err(invalid("OpenCode assistant reply text part is malformed"));
        };
        let raw: Value = serde_json::from_str(&data)
            .map_err(|_| invalid("OpenCode assistant reply text part is malformed"))?;
        let Some(text) = visible_part_text(&raw)? else {
            continue;
        };
        append_visible_text(
            &mut extracted,
            text,
            format!("session_part:{ordinal}:{data}"),
        )?;
    }
    Ok(present.then_some(extracted))
}

fn native_part_visible(
    db: &Connection,
    session: &str,
    message_id: &str,
) -> Result<Option<ExtractedText>> {
    let mut statement = db.prepare_cached(
        "SELECT id, length(CAST(data AS BLOB)),
                CASE WHEN length(CAST(data AS BLOB))<=?3 THEN data END
         FROM part
         WHERE session_id=?1 AND message_id=?2
         ORDER BY rowid
         LIMIT ?4",
    )?;
    let mut rows = statement.query(params![
        session,
        message_id,
        MAX_ASSISTANT_ROW_BYTES,
        MAX_ASSISTANT_PARTS as i64 + 1
    ])?;
    let mut present = false;
    let mut extracted = ExtractedText {
        text: String::new(),
        ending: String::new(),
        full_bytes: 0,
        binding_parts: Vec::new(),
    };
    let mut scanned = 0usize;
    while let Some(row) = rows.next()? {
        present = true;
        scanned += 1;
        if scanned > MAX_ASSISTANT_PARTS {
            return Err(invalid("OpenCode assistant reply part limit exceeded"));
        }
        let id: Option<String> = row.get(0)?;
        let size: Option<i64> = row.get(1)?;
        let data: Option<String> = row.get(2)?;
        if size.is_some_and(|size| size > MAX_ASSISTANT_ROW_BYTES) {
            return Err(invalid(
                "OpenCode assistant reply part is oversized: exceeds its 256 KiB proof limit",
            ));
        }
        let (Some(id), Some(data)) = (id, data) else {
            return Err(invalid("OpenCode assistant reply part is malformed"));
        };
        let raw: Value = serde_json::from_str(&data)
            .map_err(|_| invalid("OpenCode assistant reply part is malformed"))?;
        let Some(text) = visible_part_text(&raw)? else {
            continue;
        };
        append_visible_text(&mut extracted, text, format!("part:{id}:{data}"))?;
    }
    Ok(present.then_some(extracted))
}

fn inline_visible_text(message: &Value) -> Result<ExtractedText> {
    let mut extracted = ExtractedText {
        text: String::new(),
        ending: String::new(),
        full_bytes: 0,
        binding_parts: Vec::new(),
    };
    let Some(blocks) = message.get("content").and_then(Value::as_array) else {
        return Ok(extracted);
    };
    if blocks.len() > MAX_ASSISTANT_PARTS {
        return Err(invalid("OpenCode assistant reply part limit exceeded"));
    }
    for (index, block) in blocks.iter().enumerate() {
        let Some(text) = visible_part_text(block)? else {
            continue;
        };
        append_visible_text(&mut extracted, text, format!("inline:{index}:{block}"))?;
    }
    Ok(extracted)
}

fn extract_visible_text(
    db: &Connection,
    schema: &SessionRelationshipColumns,
    message: &Value,
    session: &str,
    message_id: &str,
) -> Result<ExtractedText> {
    if let Some(extracted) = session_part_visible(db, session, message_id)? {
        return Ok(extracted);
    }
    if schema.native_parts
        && let Some(extracted) = native_part_visible(db, session, message_id)?
    {
        return Ok(extracted);
    }
    inline_visible_text(message)
}

/// Whether an assistant row is an incidental progress/tool step rather than a
/// substantive visible answer. Text emitted by these steps must never be
/// selected as the final response.
fn message_is_progress(message: &Value) -> bool {
    matches!(
        message.get("finish").and_then(Value::as_str),
        Some(
            "tool-calls"
                | "tool_calls"
                | "tool-use"
                | "tool_use"
                | "step"
                | "progress"
                | "status"
                | "partial"
        )
    )
}

fn next_idle_boundary(
    db: &Connection,
    cursor: &Cursor,
    session: &str,
    seq: i64,
) -> Result<Option<IdleBoundary>> {
    let mut statement = db.prepare_cached(
        "SELECT seq, CASE WHEN length(CAST(data AS BLOB))<=?4 AND json_valid(data)
                          THEN data END
         FROM session_message
         WHERE session_id=?1 AND rowid<=?2 AND type='idle' AND seq>?3
         ORDER BY seq, id
         LIMIT 2",
    )?;
    let mut rows = statement.query(params![session, cursor.message_max, seq, MAX_ROW_BYTES])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let boundary_seq: i64 = row.get(0)?;
    let data: Option<String> = row.get(1)?;
    if let Some(next) = rows.next()? {
        let next_seq: i64 = next.get(0)?;
        if next_seq == boundary_seq {
            return Err(invalid(
                "OpenCode assistant reply completion boundary is ambiguous",
            ));
        }
    }
    let complete = data
        .and_then(|data| serde_json::from_str::<Value>(&data).ok())
        .and_then(|raw| {
            raw.get("outcome")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .is_some_and(|outcome| matches!(outcome.as_str(), "succeeded" | "interrupted" | "failed"));
    Ok(Some(IdleBoundary {
        seq: boundary_seq,
        complete,
    }))
}

/// Whether a later *substantive visible* assistant answer in the same turn
/// supersedes this candidate. Incidental progress or tool-only/reasoning-only
/// steps never displace the visible final answer.
fn has_later_substantive_assistant(
    db: &Connection,
    schema: &SessionRelationshipColumns,
    cursor: &Cursor,
    session: &str,
    native_id: &str,
    seq: i64,
    next_idle_seq: Option<i64>,
) -> Result<bool> {
    let mut statement = db.prepare_cached(
        "SELECT id, length(CAST(data AS BLOB)),
                CASE WHEN length(CAST(data AS BLOB))<=?5 THEN data END
         FROM session_message
         WHERE session_id=?1 AND rowid<=?2 AND type='assistant'
           AND (seq>?3 OR (seq=?3 AND id<>?4))
           AND (?6 IS NULL OR seq<?6)
         ORDER BY seq, id
         LIMIT ?7",
    )?;
    let mut rows = statement.query(params![
        session,
        cursor.message_max,
        seq,
        native_id,
        MAX_ASSISTANT_ROW_BYTES,
        next_idle_seq,
        MAX_ASSISTANT_PARTS as i64 + 1
    ])?;
    let mut scanned = 0usize;
    while let Some(row) = rows.next()? {
        scanned += 1;
        if scanned > MAX_ASSISTANT_PARTS {
            return Err(invalid("OpenCode assistant reply part limit exceeded"));
        }
        let id: String = row.get(0)?;
        let size: Option<i64> = row.get(1)?;
        let data: Option<String> = row.get(2)?;
        if size.is_some_and(|size| size > MAX_ASSISTANT_ROW_BYTES) {
            return Err(invalid(
                "OpenCode assistant reply message is oversized: exceeds its 256 KiB proof limit",
            ));
        }
        let Some(data) = data else {
            return Err(invalid("OpenCode assistant reply message is malformed"));
        };
        let message: Value = serde_json::from_str(&data)
            .map_err(|_| invalid("OpenCode assistant reply message is malformed"))?;
        if message_is_progress(&message) {
            continue;
        }
        let extracted = extract_visible_text(db, schema, &message, session, &id)?;
        if !extracted.text.is_empty() {
            return Ok(true);
        }
    }
    Ok(false)
}

fn assistant_message_data(db: &Connection, rowid: i64) -> Result<String> {
    let (size, data): (Option<i64>, Option<String>) = db
        .prepare_cached(
            "SELECT length(CAST(data AS BLOB)),
                    CASE WHEN length(CAST(data AS BLOB))<=?2 THEN data END
             FROM session_message WHERE rowid=?1",
        )?
        .query_row(params![rowid, MAX_ASSISTANT_ROW_BYTES], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
    if size.is_some_and(|size| size > MAX_ASSISTANT_ROW_BYTES) {
        return Err(invalid(
            "OpenCode assistant reply message is oversized: exceeds its 256 KiB proof limit",
        ));
    }
    data.ok_or_else(|| invalid("OpenCode assistant reply message is malformed"))
}

fn feed_digest(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_be_bytes());
    hash.update(bytes);
}

#[allow(clippy::too_many_arguments)]
fn assistant_reply_digest(
    event_id: &str,
    turn_id: &str,
    session: &str,
    native_id: &str,
    rowid: i64,
    seq: i64,
    updated: i64,
    revision: u32,
    observed_at_unix_ns: u64,
    final_step: bool,
    complete: bool,
    message_raw: &str,
    text: &str,
    full_bytes: usize,
    truncated: bool,
    binding_parts: &[String],
) -> String {
    let mut hash = Sha256::new();
    hash.update(b"agenturm.opencode-assistant-reply/1");
    for value in [rowid, seq, updated] {
        hash.update(value.to_be_bytes());
    }
    hash.update(revision.to_be_bytes());
    hash.update(observed_at_unix_ns.to_be_bytes());
    hash.update([u8::from(final_step), u8::from(complete)]);
    for value in [event_id, turn_id, session, native_id, message_raw, text] {
        feed_digest(&mut hash, value.as_bytes());
    }
    hash.update((binding_parts.len() as u64).to_be_bytes());
    for value in binding_parts {
        feed_digest(&mut hash, value.as_bytes());
    }
    // Keep the historic digest byte-for-byte unchanged for complete replies so
    // stored admissions remain valid. Truncated replies are a new state and add
    // their exact full length to the proof.
    if truncated {
        hash.update(b"agenturm.opencode-assistant-truncated/1");
        hash.update((full_bytes as u64).to_be_bytes());
        hash.update((text.len() as u64).to_be_bytes());
    }
    format!("{:x}", hash.finalize())
}

/// Reconstructs exactly selected visible final assistant replies from a
/// bounded read-only SQLite snapshot. Cursor, source epoch, session, message
/// event identity, timestamp, turn boundary, revision coordinate and (when
/// supplied) the exact `oc7:` admission digest must all match before text is
/// returned. Intermediate assistant steps, tool-only/reasoning-only steps,
/// hidden part types and incomplete progress are withheld.
pub fn prove_assistant_replies(
    path: &Path,
    raw_cursor: &str,
    session: &str,
    evidence: &[AssistantTextEvidence<'_>],
) -> Result<ProvenAssistantReplies> {
    if evidence.len() > MAX_ASSISTANT_EVIDENCE
        || session.is_empty()
        || session.len() > 256
        || session.chars().any(char::is_control)
    {
        return Err(invalid(
            "OpenCode assistant reply selection exceeds its bound",
        ));
    }
    let mut wanted: BTreeMap<&str, &AssistantTextEvidence<'_>> = BTreeMap::new();
    for row in evidence {
        if row.event_id.is_empty()
            || row.event_id.len() > 256
            || row.turn_id.is_empty()
            || row.turn_id.len() > 200
            || wanted.insert(row.event_id, row).is_some()
        {
            return Err(invalid("OpenCode assistant reply selection is ambiguous"));
        }
    }
    let checkpoint =
        PromptSourceStamp(fingerprint(path).map_err(|_| invalid(ASSISTANT_SOURCE_CHANGED))?);
    let (epoch, signature) = &checkpoint.0;
    let cursor = Cursor::parse(raw_cursor)?
        .filter(|cursor| cursor.turns && cursor.epoch == *epoch)
        .ok_or_else(|| invalid(ASSISTANT_SOURCE_CHANGED))?;
    let recent_checkpoint = raw_cursor.starts_with("oc6:");
    let has_digest = evidence.iter().any(|row| row.admitted_proof.is_some());
    let current_sweep = cursor.signature == *signature
        || cursor.signature == failure_projection_signature(signature);
    if !recent_checkpoint && !has_digest && !current_sweep {
        return Err(invalid(ASSISTANT_SOURCE_CHANGED));
    }
    preflight_sidecars(path)?;
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(std::time::Duration::from_millis(250))?;
    db.execute_batch("PRAGMA query_only=ON; BEGIN")?;
    let schema = check_schema(&db).map_err(|error| {
        if error.to_string() == "unsupported OpenCode SQLite layout" {
            invalid(ASSISTANT_SCHEMA_UNSUPPORTED)
        } else {
            error
        }
    })?;

    let mut candidates: BTreeMap<String, Candidate> = BTreeMap::new();
    {
        let mut statement = db.prepare(
            "SELECT rowid, id, seq, time_updated, type
             FROM session_message
             WHERE session_id=?1 AND rowid<=?2
               AND length(CAST(id AS BLOB)) BETWEEN 1 AND 512
             ORDER BY rowid
             LIMIT ?3",
        )?;
        let mut rows =
            statement.query(params![session, cursor.message_max, MAX_SOURCE_ROWS + 1])?;
        let mut count = 0i64;
        while let Some(row) = rows.next()? {
            count += 1;
            if count > MAX_SOURCE_ROWS {
                return Err(invalid(
                    "OpenCode assistant reply source row limit exceeded",
                ));
            }
            let rowid: i64 = row.get(0)?;
            let native_id: String = row.get(1)?;
            let seq: i64 = row.get(2)?;
            let updated: i64 = row.get(3)?;
            let kind: Option<String> = row.get(4)?;
            let event_id = wire_id(epoch, "message", session, &native_id, "message");
            if wanted.contains_key(event_id.as_str())
                && candidates
                    .insert(
                        event_id,
                        Candidate {
                            rowid,
                            native_id,
                            seq,
                            updated,
                            kind,
                        },
                    )
                    .is_some()
            {
                return Err(invalid("OpenCode assistant reply identity is ambiguous"));
            }
        }
    }

    let mut replies = BTreeMap::new();
    for (event_id, expected) in wanted {
        let Some(candidate) = candidates.get(event_id) else {
            continue;
        };
        if candidate.kind.as_deref() != Some("assistant")
            || candidate.rowid <= 0
            || candidate.seq < 0
            || candidate.updated < 0
        {
            continue;
        }
        if !recent_checkpoint
            && expected.admitted_proof.is_none()
            && expected.revision != cursor.revision
        {
            continue;
        }
        if expected.revision > cursor.revision {
            continue;
        }
        let Ok(native_stamp) = stamp(candidate.updated) else {
            continue;
        };
        if native_stamp.parse::<u64>().ok() != Some(expected.observed_at_unix_ns) {
            continue;
        }
        let turn = match verified_turn(&db, &cursor, session, candidate.seq)? {
            Some(turn) => turn,
            None => continue,
        };
        if turn != expected.turn_id {
            continue;
        }
        let boundary = next_idle_boundary(&db, &cursor, session, candidate.seq)?;
        if has_later_substantive_assistant(
            &db,
            &schema,
            &cursor,
            session,
            &candidate.native_id,
            candidate.seq,
            boundary.as_ref().map(|boundary| boundary.seq),
        )? {
            continue;
        }
        let message_raw = assistant_message_data(&db, candidate.rowid)?;
        let message: Value = serde_json::from_str(&message_raw)
            .map_err(|_| invalid("OpenCode assistant reply message is malformed"))?;
        if message_is_progress(&message) {
            continue;
        }
        let extracted =
            extract_visible_text(&db, &schema, &message, session, &candidate.native_id)?;
        if extracted.text.is_empty() {
            continue;
        }
        let complete = boundary.as_ref().is_some_and(|boundary| boundary.complete);
        let truncated = extracted.text.len() < extracted.full_bytes;
        let digest = assistant_reply_digest(
            event_id,
            &turn,
            session,
            &candidate.native_id,
            candidate.rowid,
            candidate.seq,
            candidate.updated,
            expected.revision,
            expected.observed_at_unix_ns,
            true,
            complete,
            &message_raw,
            &extracted.text,
            extracted.full_bytes,
            truncated,
            &extracted.binding_parts,
        );
        let admitted_proof = format!("{ASSISTANT_PROOF_PREFIX}{digest}");
        if let Some(provided) = expected.admitted_proof
            && provided != admitted_proof
        {
            continue;
        }
        replies.insert(
            event_id.to_owned(),
            ProvenAssistantText {
                event_id: event_id.to_owned(),
                text: extracted.text,
                ending: truncated
                    .then_some(extracted.ending)
                    .filter(|ending| !ending.is_empty()),
                turn_id: turn,
                observed_at_unix_ns: expected.observed_at_unix_ns,
                final_step: true,
                complete,
                truncated,
                full_bytes: extracted.full_bytes,
                text_limit_bytes: MAX_ASSISTANT_TEXT_BYTES,
                admitted_proof,
            },
        );
    }
    checkpoint.verify(path)?;
    Ok(ProvenAssistantReplies {
        replies,
        stamp: checkpoint,
    })
}
