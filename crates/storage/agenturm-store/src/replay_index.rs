//! Exact, bounded replay metadata for explicit CompactStore format v3.
//!
//! The orchestrator owns composing and validating this fragment in the v3
//! schema. This module deliberately does not install it or hook it into
//! admission/retention. Callers must validate the containing v3 database, open
//! these helpers, and perform mutations inside the same immediate transaction as
//! the receipt, observation, and checkpoint changes they protect.
//!
//! Normal retired identities are packed by source into bounded Zstandard
//! frames. Each event's complete retired revision set stays in one frame,
//! making exact digest lookup and newer-revision checks bounded to one frame.
//! An event with more revisions than fit in one frame is kept in an exact
//! WITHOUT ROWID overflow table rather than split or truncated.
//! Integrity checks are consistency checks, not authenticity: the expected-count
//! manifest, frame checksums, and locators are unkeyed values in the same
//! mutable database and cannot authenticate against a writer able to change it.

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::{self, Display, Formatter};
use std::io::{Cursor, Read};

/// DDL owned by this module; the v3 schema composer must include it verbatim.
pub const SCHEMA_FRAGMENT: &str = concat!(
    "CREATE TABLE agenturm_v3_replay_blocks (\n",
    "    source_id TEXT NOT NULL COLLATE BINARY\n",
    "        CHECK(length(CAST(source_id AS BLOB)) BETWEEN 1 AND 96),\n",
    "    first_event_id TEXT NOT NULL COLLATE BINARY\n",
    "        CHECK(length(CAST(first_event_id AS BLOB)) BETWEEN 1 AND 256),\n",
    "    last_event_id TEXT NOT NULL COLLATE BINARY\n",
    "        CHECK(length(CAST(last_event_id AS BLOB)) BETWEEN 1 AND 256),\n",
    "    record_count INTEGER NOT NULL CHECK(record_count BETWEEN 1 AND 256),\n",
    "    raw_length INTEGER NOT NULL CHECK(raw_length BETWEEN 1 AND 131072),\n",
    "    frame_digest BLOB NOT NULL\n",
    "        CHECK(typeof(frame_digest) = 'blob' AND length(frame_digest) = 32),\n",
    "    frame BLOB NOT NULL\n",
    "        CHECK(typeof(frame) = 'blob' AND length(frame) BETWEEN 1 AND 131072),\n",
    "    PRIMARY KEY(source_id, last_event_id),\n",
    "    CHECK(first_event_id <= last_event_id)\n",
    ") WITHOUT ROWID;\n",
    "\n",
    "CREATE TABLE agenturm_v3_replay_overflow (\n",
    "    source_id TEXT NOT NULL COLLATE BINARY\n",
    "        CHECK(length(CAST(source_id AS BLOB)) BETWEEN 1 AND 96),\n",
    "    event_id TEXT NOT NULL COLLATE BINARY\n",
    "        CHECK(length(CAST(event_id AS BLOB)) BETWEEN 1 AND 256),\n",
    "    revision INTEGER NOT NULL CHECK(revision BETWEEN 0 AND 4294967295),\n",
    "    event_digest BLOB NOT NULL\n",
    "        CHECK(typeof(event_digest) = 'blob' AND length(event_digest) = 32),\n",
    "    PRIMARY KEY(source_id, event_id, revision)\n",
    ") WITHOUT ROWID;\n",
    "\n",
    "CREATE TABLE agenturm_v3_replay_manifest (\n",
    "    source_id TEXT NOT NULL COLLATE BINARY\n",
    "        CHECK(length(CAST(source_id AS BLOB)) BETWEEN 1 AND 96),\n",
    "    retired_revision_count INTEGER NOT NULL CHECK(retired_revision_count >= 0),\n",
    "    PRIMARY KEY(source_id)\n",
    ") WITHOUT ROWID;"
);

const BLOCK_TABLE: &str = "agenturm_v3_replay_blocks";
const OVERFLOW_TABLE: &str = "agenturm_v3_replay_overflow";
const MANIFEST_TABLE: &str = "agenturm_v3_replay_manifest";
const MAX_SOURCE_ID_BYTES: usize = 96;
const MAX_EVENT_ID_BYTES: usize = 256;
/// Limits decompression, records per frame, and worst-case encoded frame size.
pub const MAX_BLOCK_RECORDS: usize = 256;
pub const MAX_FRAME_BYTES: usize = 128 * 1024;
const MAX_BATCH_RECORDS: usize = 2048;
const FRAME_MAGIC: &[u8; 4] = b"ARIX";
const FRAME_VERSION: u8 = 1;
const FRAME_HEADER_BYTES: usize = 7;
const MAX_ZSTD_WINDOW_LOG: u32 = 17;
const BLOCK_COLUMNS: &str = "CASE WHEN typeof(source_id) = 'text'
                                         AND length(CAST(source_id AS BLOB)) BETWEEN 1 AND 96
                                    THEN source_id ELSE '' END,
                              CASE WHEN typeof(first_event_id) = 'text'
                                         AND length(CAST(first_event_id AS BLOB)) BETWEEN 1 AND 256
                                    THEN first_event_id ELSE '' END,
                              CASE WHEN typeof(last_event_id) = 'text'
                                         AND length(CAST(last_event_id AS BLOB)) BETWEEN 1 AND 256
                                    THEN last_event_id ELSE '' END,
                              record_count, raw_length,
                              CASE WHEN typeof(frame_digest) = 'blob'
                                         AND length(frame_digest) = 32
                                   THEN frame_digest ELSE NULL END,
                              CASE WHEN typeof(frame) = 'blob'
                                         AND length(frame) BETWEEN 1 AND 131072
                                   THEN frame ELSE NULL END";

/// Errors returned by the exact retired-event replay index.
#[derive(Debug)]
pub enum ReplayIndexError {
    InvalidInput(&'static str),
    SchemaMismatch,
    EventConflict { event_id: String },
    CorruptState(&'static str),
    Sqlite(rusqlite::Error),
    Compression(std::io::Error),
}

impl Display for ReplayIndexError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(message) => {
                write!(formatter, "invalid replay index input: {message}")
            }
            Self::SchemaMismatch => {
                formatter.write_str("compact v3 replay index schema is invalid")
            }
            Self::EventConflict { event_id } => {
                write!(
                    formatter,
                    "event ID was reused with different content: {event_id}"
                )
            }
            Self::CorruptState(message) => {
                write!(formatter, "corrupt compact v3 replay index: {message}")
            }
            Self::Sqlite(error) => Display::fmt(error, formatter),
            Self::Compression(error) => Display::fmt(error, formatter),
        }
    }
}

impl std::error::Error for ReplayIndexError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Sqlite(error) => Some(error),
            Self::Compression(error) => Some(error),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for ReplayIndexError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

/// Internal outcome of an idempotent retired-event write.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RecordOutcome {
    Inserted,
    Replay,
}

/// One exact retired event revision and its full SHA-256 digest.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RetiredEvent {
    pub(crate) source_id: String,
    pub(crate) event_id: String,
    pub(crate) revision: u32,
    pub(crate) event_digest: [u8; 32],
}

/// Connection-level operations over the module-owned v3 replay-index tables.
struct ReplayIndex<'connection> {
    connection: &'connection Connection,
}

impl<'connection> ReplayIndex<'connection> {
    /// Finds the exact digest for one retired `(source,event,revision)` key.
    fn digest(
        &self,
        source_id: &str,
        event_id: &str,
        revision: u32,
    ) -> Result<Option<[u8; 32]>, ReplayIndexError> {
        validate_identity(source_id, event_id)?;
        let block = self.checked_next_block(source_id, event_id)?;
        let block_group = block
            .as_ref()
            .and_then(|(_, groups)| find_group(groups, event_id));
        if let Some(group) = block_group {
            if self
                .latest_overflow_revision(source_id, event_id)?
                .is_some()
            {
                return Err(ReplayIndexError::CorruptState(
                    "event revisions are split between replay storage tiers",
                ));
            }
            return Ok(group
                .revisions
                .iter()
                .find(|(value, _)| *value == revision)
                .map(|(_, digest)| *digest));
        }
        self.overflow_digest(source_id, event_id, revision)
    }

    /// Returns the greatest retired revision for one exact source/event key.
    fn latest_revision(
        &self,
        source_id: &str,
        event_id: &str,
    ) -> Result<Option<u32>, ReplayIndexError> {
        validate_identity(source_id, event_id)?;
        let overflow_latest = self.latest_overflow_revision(source_id, event_id)?;
        let block = self.checked_next_block(source_id, event_id)?;
        let block_latest = block
            .as_ref()
            .and_then(|(_, groups)| find_group(groups, event_id))
            .and_then(|group| group.revisions.last())
            .map(|(revision, _)| *revision);
        if overflow_latest.is_some() && block_latest.is_some() {
            return Err(ReplayIndexError::CorruptState(
                "event revisions are split between replay storage tiers",
            ));
        }
        Ok(overflow_latest.or(block_latest))
    }

    fn latest_overflow_revision(
        &self,
        source_id: &str,
        event_id: &str,
    ) -> Result<Option<u32>, ReplayIndexError> {
        let overflow_latest: Option<i64> = self.connection.query_row(
            "SELECT MAX(revision) FROM agenturm_v3_replay_overflow
                 WHERE source_id = ?1 AND event_id = ?2",
            params![source_id, event_id],
            |row| row.get(0),
        )?;
        overflow_latest
            .map(|revision| {
                u32::try_from(revision).map_err(|_| {
                    ReplayIndexError::CorruptState("overflow revision is out of range")
                })
            })
            .transpose()
    }

    /// Whether a newer retired revision supersedes `revision`.
    fn has_newer_revision(
        &self,
        source_id: &str,
        event_id: &str,
        revision: u32,
    ) -> Result<bool, ReplayIndexError> {
        Ok(self
            .latest_revision(source_id, event_id)?
            .is_some_and(|latest| latest > revision))
    }

    /// Records a retired key without weakening exact digest conflict checks.
    ///
    /// A caller-owned immediate transaction is required so block replacement,
    /// overflow promotion, receipts, and checkpoint updates can commit or roll
    /// back together. The same key and all 32 digest bytes is a no-op replay;
    /// a changed digest conflicts.
    fn record(
        &self,
        source_id: &str,
        event_id: &str,
        revision: u32,
        event_digest: [u8; 32],
    ) -> Result<RecordOutcome, ReplayIndexError> {
        let outcome = self.record_data(source_id, event_id, revision, event_digest)?;
        if outcome == RecordOutcome::Inserted {
            self.increment_manifest(source_id, 1)?;
        }
        Ok(outcome)
    }

    fn record_data(
        &self,
        source_id: &str,
        event_id: &str,
        revision: u32,
        event_digest: [u8; 32],
    ) -> Result<RecordOutcome, ReplayIndexError> {
        validate_identity(source_id, event_id)?;

        let overflow_has_event = self.overflow_has_event(source_id, event_id)?;
        let next_block = self.checked_next_block(source_id, event_id)?;
        let block_group = next_block
            .as_ref()
            .and_then(|(_, groups)| find_group(groups, event_id));
        if overflow_has_event && block_group.is_some() {
            return Err(ReplayIndexError::CorruptState(
                "event revisions are split between replay storage tiers",
            ));
        }

        if overflow_has_event {
            if let Some(existing) = self.overflow_digest(source_id, event_id, revision)? {
                return compare_existing(event_id, existing, event_digest);
            }
            self.insert_overflow(source_id, event_id, revision, event_digest)?;
            return Ok(RecordOutcome::Inserted);
        }

        if let Some((block, mut groups)) = next_block {
            if let Some(group) = find_group_mut(&mut groups, event_id) {
                if let Some((_, existing)) = group
                    .revisions
                    .iter()
                    .find(|(stored_revision, _)| *stored_revision == revision)
                {
                    return compare_existing(event_id, *existing, event_digest);
                }
                insert_revision(group, revision, event_digest);
                if group.revisions.len() > MAX_BLOCK_RECORDS {
                    let overflow = groups
                        .iter()
                        .position(|candidate| candidate.event_id == event_id)
                        .ok_or(ReplayIndexError::CorruptState(
                            "oversized event group disappeared",
                        ))?;
                    let oversized = groups.remove(overflow);
                    self.replace_block(&block, &groups)?;
                    for (stored_revision, digest) in oversized.revisions {
                        self.insert_overflow(
                            source_id,
                            &oversized.event_id,
                            stored_revision,
                            digest,
                        )?;
                    }
                    return Ok(RecordOutcome::Inserted);
                }
            } else {
                groups.push(EventGroup {
                    event_id: event_id.to_owned(),
                    revisions: vec![(revision, event_digest)],
                });
                groups.sort_by(|left, right| left.event_id.cmp(&right.event_id));
            }
            self.replace_or_split_block(&block, &groups)?;
            return Ok(RecordOutcome::Inserted);
        }

        let group = EventGroup {
            event_id: event_id.to_owned(),
            revisions: vec![(revision, event_digest)],
        };
        if let Some(last) = self.last_block(source_id)? {
            let mut groups = decode_block(&last)?;
            groups.push(group);
            groups.sort_by(|left, right| left.event_id.cmp(&right.event_id));
            self.replace_or_split_block(&last, &groups)?;
        } else {
            self.insert_block(source_id, &[group])?;
        }
        Ok(RecordOutcome::Inserted)
    }

    fn increment_manifest(&self, source_id: &str, increment: i64) -> Result<(), ReplayIndexError> {
        if increment <= 0 {
            return Err(ReplayIndexError::CorruptState(
                "replay manifest increment is not positive",
            ));
        }
        let current: Option<i64> = self
            .connection
            .query_row(
                "SELECT CASE WHEN typeof(retired_revision_count) = 'integer'
                          AND retired_revision_count >= 0
                     THEN retired_revision_count ELSE -1 END
         FROM agenturm_v3_replay_manifest
         WHERE source_id = ?1",
                [source_id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(current) = current {
            let next = current
                .checked_add(increment)
                .filter(|value| current >= 0 && *value >= 0)
                .ok_or(ReplayIndexError::CorruptState(
                    "replay manifest revision count overflowed",
                ))?;
            let updated = self.connection.execute(
                "UPDATE agenturm_v3_replay_manifest
                 SET retired_revision_count = ?2
                 WHERE source_id = ?1 AND retired_revision_count = ?3",
                params![source_id, next, current],
            )?;
            if updated != 1 {
                return Err(ReplayIndexError::CorruptState(
                    "replay manifest changed during a write transaction",
                ));
            }
        } else {
            let inserted = self.connection.execute(
                "INSERT INTO agenturm_v3_replay_manifest
                     (source_id, retired_revision_count)
                 VALUES (?1, ?2)",
                params![source_id, increment],
            )?;
            if inserted != 1 {
                return Err(ReplayIndexError::CorruptState(
                    "replay manifest insert did not affect one row",
                ));
            }
        }
        Ok(())
    }

    /// Reads the single indexed candidate and verifies its immediate locator
    /// neighbors before allowing a gap lookup to return `None`.
    ///
    /// This is deliberately bounded to the candidate and one following header.
    /// The following range detects a later overlapping locator that could hide
    /// an exact record behind the first candidate. A source-wide integrity
    /// sweep belongs to the orchestrator's v3 integrity path, not an ordinary
    /// exact lookup. Consequently, this cannot discover a row whose corrupted
    /// `last_event_id` moves it entirely outside the indexed candidate set, or
    /// a row deleted from the index; those cases require the source-wide path.
    fn checked_next_block(
        &self,
        source_id: &str,
        event_id: &str,
    ) -> Result<Option<(StoredBlock, Vec<EventGroup>)>, ReplayIndexError> {
        let Some(block) = self.next_block(source_id, event_id)? else {
            return Ok(None);
        };
        self.validate_block_neighbors(&block)?;
        let groups = decode_block(&block)?;
        Ok(Some((block, groups)))
    }

    fn validate_block_neighbors(&self, block: &StoredBlock) -> Result<(), ReplayIndexError> {
        let next = self.following_block_range(&block.source_id, &block.last_event_id)?;
        if next
            .as_ref()
            .is_some_and(|candidate| candidate.first_event_id <= block.last_event_id)
        {
            return Err(ReplayIndexError::CorruptState(
                "replay block locator ranges overlap",
            ));
        }
        Ok(())
    }

    fn following_block_range(
        &self,
        source_id: &str,
        last_event_id: &str,
    ) -> Result<Option<BlockRange>, ReplayIndexError> {
        let sql = "SELECT
                       CASE WHEN typeof(first_event_id) = 'text'
                                  AND length(CAST(first_event_id AS BLOB)) BETWEEN 1 AND 256
                            THEN first_event_id ELSE '' END,
                       CASE WHEN typeof(last_event_id) = 'text'
                                  AND length(CAST(last_event_id AS BLOB)) BETWEEN 1 AND 256
                            THEN last_event_id ELSE '' END
             FROM agenturm_v3_replay_blocks
             WHERE source_id = ?1 AND last_event_id > ?2 COLLATE BINARY
             ORDER BY last_event_id COLLATE BINARY LIMIT 1";
        read_block_range(self.connection, sql, params![source_id, last_event_id])
    }

    fn overflow_has_event(
        &self,
        source_id: &str,
        event_id: &str,
    ) -> Result<bool, ReplayIndexError> {
        Ok(self.connection.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM agenturm_v3_replay_overflow
                 WHERE source_id = ?1 AND event_id = ?2
             )",
            params![source_id, event_id],
            |row| row.get(0),
        )?)
    }

    fn overflow_digest(
        &self,
        source_id: &str,
        event_id: &str,
        revision: u32,
    ) -> Result<Option<[u8; 32]>, ReplayIndexError> {
        let bytes: Option<Vec<u8>> = self
            .connection
            .query_row(
                "SELECT event_digest FROM agenturm_v3_replay_overflow
                 WHERE source_id = ?1 AND event_id = ?2 AND revision = ?3",
                params![source_id, event_id, i64::from(revision)],
                |row| row.get(0),
            )
            .optional()?;
        bytes.map(|value| exact_digest(&value)).transpose()
    }

    fn insert_overflow(
        &self,
        source_id: &str,
        event_id: &str,
        revision: u32,
        event_digest: [u8; 32],
    ) -> Result<(), ReplayIndexError> {
        self.connection.execute(
            "INSERT INTO agenturm_v3_replay_overflow
                 (source_id, event_id, revision, event_digest)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                source_id,
                event_id,
                i64::from(revision),
                event_digest.as_slice()
            ],
        )?;
        Ok(())
    }

    fn next_block(
        &self,
        source_id: &str,
        event_id: &str,
    ) -> Result<Option<StoredBlock>, ReplayIndexError> {
        let sql = format!(
            "SELECT {BLOCK_COLUMNS} FROM agenturm_v3_replay_blocks
             WHERE source_id = ?1 AND last_event_id >= ?2 COLLATE BINARY
             ORDER BY last_event_id COLLATE BINARY LIMIT 1"
        );
        read_block(self.connection, &sql, params![source_id, event_id])
    }

    fn next_block_range(
        &self,
        source_id: &str,
        event_id: &str,
    ) -> Result<Option<BlockRange>, ReplayIndexError> {
        let sql = "SELECT
                       CASE WHEN typeof(first_event_id) = 'text'
                                  AND length(CAST(first_event_id AS BLOB)) BETWEEN 1 AND 256
                            THEN first_event_id ELSE '' END,
                       CASE WHEN typeof(last_event_id) = 'text'
                                  AND length(CAST(last_event_id AS BLOB)) BETWEEN 1 AND 256
                            THEN last_event_id ELSE '' END
             FROM agenturm_v3_replay_blocks
             WHERE source_id = ?1 AND last_event_id >= ?2 COLLATE BINARY
             ORDER BY last_event_id COLLATE BINARY LIMIT 1";
        read_block_range(self.connection, sql, params![source_id, event_id])
    }

    fn last_block(&self, source_id: &str) -> Result<Option<StoredBlock>, ReplayIndexError> {
        let sql = format!(
            "SELECT {BLOCK_COLUMNS} FROM agenturm_v3_replay_blocks
             WHERE source_id = ?1
             ORDER BY last_event_id COLLATE BINARY DESC LIMIT 1"
        );
        read_block(self.connection, &sql, params![source_id])
    }

    fn replace_or_split_block(
        &self,
        previous: &StoredBlock,
        groups: &[EventGroup],
    ) -> Result<(), ReplayIndexError> {
        let record_count = group_record_count(groups)?;
        if groups.is_empty() {
            return self.delete_block(previous);
        }
        if record_count <= MAX_BLOCK_RECORDS {
            return self.replace_block(previous, groups);
        }

        let split = balanced_split(groups)?;
        self.delete_block(previous)?;
        self.insert_block(previous.source_id.as_str(), &groups[..split])?;
        self.insert_block(previous.source_id.as_str(), &groups[split..])?;
        Ok(())
    }

    fn replace_block(
        &self,
        previous: &StoredBlock,
        groups: &[EventGroup],
    ) -> Result<(), ReplayIndexError> {
        self.delete_block(previous)?;
        if !groups.is_empty() {
            self.insert_block(previous.source_id.as_str(), groups)?;
        }
        Ok(())
    }

    fn delete_block(&self, block: &StoredBlock) -> Result<(), ReplayIndexError> {
        let deleted = self.connection.execute(
            "DELETE FROM agenturm_v3_replay_blocks
             WHERE source_id = ?1 AND last_event_id = ?2",
            params![block.source_id, block.last_event_id],
        )?;
        if deleted != 1 {
            return Err(ReplayIndexError::CorruptState(
                "replay block changed during a write transaction",
            ));
        }
        Ok(())
    }

    fn insert_block(&self, source_id: &str, groups: &[EventGroup]) -> Result<(), ReplayIndexError> {
        if groups.is_empty() {
            return Err(ReplayIndexError::CorruptState("empty replay block"));
        }
        let record_count = group_record_count(groups)?;
        if record_count == 0 || record_count > MAX_BLOCK_RECORDS {
            return Err(ReplayIndexError::CorruptState(
                "replay block record count is outside its bound",
            ));
        }
        let first = &groups[0].event_id;
        let last = &groups[groups.len() - 1].event_id;
        if let Some(candidate) = self.next_block_range(source_id, first)? {
            let following = self.following_block_range(source_id, &candidate.last_event_id)?;
            if following
                .as_ref()
                .is_some_and(|range| range.first_event_id <= candidate.last_event_id)
                || candidate.first_event_id <= *last
            {
                return Err(ReplayIndexError::CorruptState(
                    "replay block locator ranges overlap",
                ));
            }
        }

        let raw = encode_frame(groups)?;
        if raw.len() > MAX_FRAME_BYTES {
            return Err(ReplayIndexError::CorruptState(
                "encoded replay frame exceeds its bound",
            ));
        }
        let frame = zstd::stream::encode_all(Cursor::new(&raw), 3)
            .map_err(ReplayIndexError::Compression)?;
        if frame.is_empty() || frame.len() > MAX_FRAME_BYTES {
            return Err(ReplayIndexError::CorruptState(
                "compressed replay frame exceeds its bound",
            ));
        }
        let frame_digest: [u8; 32] = Sha256::digest(&frame).into();
        let inserted = self.connection.execute(
            "INSERT INTO agenturm_v3_replay_blocks
                 (source_id, first_event_id, last_event_id, record_count,
                  raw_length, frame_digest, frame)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                source_id,
                first,
                last,
                i64::try_from(record_count)
                    .map_err(|_| ReplayIndexError::CorruptState("record count is out of range"))?,
                i64::try_from(raw.len())
                    .map_err(|_| ReplayIndexError::CorruptState("frame length is out of range"))?,
                frame_digest.as_slice(),
                frame
            ],
        )?;
        if inserted != 1 {
            return Err(ReplayIndexError::CorruptState(
                "replay block insert did not affect one row",
            ));
        }
        Ok(())
    }
}

/// Reads the exact retired-event digest for `(source,event,revision)`.
///
/// The caller supplies the validated v3 transaction; this helper does not
/// begin/commit a transaction, touch request receipts, or alter source state.
pub(crate) fn prior_event_digest_in(
    tx: &Transaction<'_>,
    source_id: &str,
    event_id: &str,
    revision: u32,
) -> Result<Option<[u8; 32]>, ReplayIndexError> {
    ReplayIndex { connection: tx }.digest(source_id, event_id, revision)
}

/// Reads the exact retired-event digest from a connection already protected by
/// the caller's read transaction.
#[allow(dead_code)]
pub(crate) fn prior_event_digest_on_connection(
    connection: &Connection,
    source_id: &str,
    event_id: &str,
    revision: u32,
) -> Result<Option<[u8; 32]>, ReplayIndexError> {
    ReplayIndex { connection }.digest(source_id, event_id, revision)
}

/// Records one exact retired-event digest inside the caller-owned transaction.
///
/// Identical `(source,event,revision,digest)` retries are no-ops; a changed
/// full 32-byte digest returns `EventConflict`. Request receipts and history
/// batch identity remain authoritative and are not modified here.
#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn record_retired_event_in(
    tx: &Transaction<'_>,
    source_id: &str,
    event_id: &str,
    revision: u32,
    digest: [u8; 32],
) -> Result<(), ReplayIndexError> {
    ReplayIndex { connection: tx }
        .record(source_id, event_id, revision, digest)
        .map(|_| ())
}

/// Records retired observations in bounded batches.
///
/// New, single-revision event identities that append after a source's last
/// block are packed together so admission rewrites the tail frame at most once
/// per batch. Existing identities, corrections, overflow events, and
/// non-tail insertions retain the exact single-record path.
pub(crate) fn record_retired_events_in(
    tx: &Transaction<'_>,
    records: &[RetiredEvent],
) -> Result<(), ReplayIndexError> {
    if records.is_empty() {
        return Ok(());
    }
    if records.len() > MAX_BATCH_RECORDS {
        return Err(ReplayIndexError::InvalidInput(
            "retired-event batch exceeds its bound",
        ));
    }
    record_retired_event_batch_in(tx, records)
}

fn record_retired_event_batch_in(
    tx: &Transaction<'_>,
    records: &[RetiredEvent],
) -> Result<(), ReplayIndexError> {
    let index = ReplayIndex { connection: tx };
    let mut grouped = BTreeMap::<(String, String), BTreeMap<u32, [u8; 32]>>::new();
    for record in records {
        validate_identity(&record.source_id, &record.event_id)?;
        let revisions = grouped
            .entry((record.source_id.clone(), record.event_id.clone()))
            .or_default();
        if let Some(existing) = revisions.insert(record.revision, record.event_digest)
            && existing != record.event_digest
        {
            return Err(ReplayIndexError::EventConflict {
                event_id: record.event_id.clone(),
            });
        }
    }

    let mut existing = Vec::new();
    let mut append_candidates = BTreeMap::<String, Vec<EventGroup>>::new();
    for ((source_id, event_id), revisions) in grouped {
        let overflow_has_event = index.overflow_has_event(&source_id, &event_id)?;
        let block = index.checked_next_block(&source_id, &event_id)?;
        let block_group = block.as_ref().and_then(|(block, groups)| {
            (block.first_event_id.as_str() <= event_id.as_str()
                && event_id.as_str() <= block.last_event_id.as_str())
            .then(|| find_group(groups, &event_id))
            .flatten()
        });
        if overflow_has_event && block_group.is_some() {
            return Err(ReplayIndexError::CorruptState(
                "event revisions are split between replay storage tiers",
            ));
        }

        if overflow_has_event || block_group.is_some() {
            let mut needs_write = false;
            for (revision, event_digest) in &revisions {
                let stored = if overflow_has_event {
                    index.overflow_digest(&source_id, &event_id, *revision)?
                } else {
                    block_group.and_then(|group| {
                        group
                            .revisions
                            .iter()
                            .find(|(stored_revision, _)| stored_revision == revision)
                            .map(|(_, stored_digest)| *stored_digest)
                    })
                };
                if let Some(stored) = stored {
                    if stored != *event_digest {
                        return Err(ReplayIndexError::EventConflict {
                            event_id: event_id.clone(),
                        });
                    }
                } else {
                    needs_write = true;
                }
            }
            if needs_write {
                existing.extend(revisions.into_iter().map(|(revision, event_digest)| {
                    RetiredEvent {
                        source_id: source_id.clone(),
                        event_id: event_id.clone(),
                        revision,
                        event_digest,
                    }
                }));
            }
            continue;
        }

        if revisions.len() == 1 {
            append_candidates
                .entry(source_id)
                .or_default()
                .push(EventGroup {
                    event_id,
                    revisions: revisions.into_iter().collect(),
                });
        } else {
            existing.extend(
                revisions
                    .into_iter()
                    .map(|(revision, event_digest)| RetiredEvent {
                        source_id: source_id.clone(),
                        event_id: event_id.clone(),
                        revision,
                        event_digest,
                    }),
            );
        }
    }

    // Keep correction and non-tail behavior on the established exact path.
    // The append path below only sees new event IDs after this write completes.
    for record in existing {
        index.record(
            &record.source_id,
            &record.event_id,
            record.revision,
            record.event_digest,
        )?;
    }

    for (source_id, groups) in append_candidates {
        let last = index.last_block(&source_id)?;
        if last.as_ref().is_some_and(|block| {
            groups
                .iter()
                .any(|group| group.event_id <= block.last_event_id)
        }) {
            for group in groups {
                for (revision, event_digest) in group.revisions {
                    index.record(&source_id, &group.event_id, revision, event_digest)?;
                }
            }
            continue;
        }

        let inserted_revisions = i64::try_from(groups.len()).map_err(|_| {
            ReplayIndexError::CorruptState("retired revision count is out of range")
        })?;
        let mut all_groups = if let Some(last) = last {
            let groups = decode_block(&last)?;
            index.delete_block(&last)?;
            groups
        } else {
            Vec::new()
        };
        all_groups.extend(groups);
        all_groups.sort_by(|left, right| left.event_id.cmp(&right.event_id));

        let mut block = Vec::new();
        let mut block_records = 0usize;
        for group in all_groups {
            let group_records = group.revisions.len();
            if group_records > MAX_BLOCK_RECORDS {
                if !block.is_empty() {
                    index.insert_block(&source_id, &block)?;
                    block.clear();
                    block_records = 0;
                }
                for (revision, digest) in group.revisions {
                    index.insert_overflow(&source_id, &group.event_id, revision, digest)?;
                }
                continue;
            }
            if block_records + group_records > MAX_BLOCK_RECORDS {
                index.insert_block(&source_id, &block)?;
                block.clear();
                block_records = 0;
            }
            block_records += group_records;
            block.push(group);
        }
        if !block.is_empty() {
            index.insert_block(&source_id, &block)?;
        }
        // The preflight above permits only a single revision per unseen event
        // on this path, so every appended group contributes exactly one row.
        if inserted_revisions > 0 {
            index.increment_manifest(&source_id, inserted_revisions)?;
        }
    }
    Ok(())
}

/// Validates all replay metadata for one source in the caller's stable
/// transaction, using memory bounded to one frame and one overflow row.
///
/// The manifest detects missing or extra revision rows, including a whole
/// block/frame deletion. Frame checksums and canonical locators detect
/// accidental corruption, but are unkeyed and do not authenticate against a
/// writer able to recompute them.
pub(crate) fn validate_source_integrity_in(
    tx: &Transaction<'_>,
    source_id: &str,
) -> Result<(), ReplayIndexError> {
    if !valid_identifier(source_id, MAX_SOURCE_ID_BYTES) {
        return Err(ReplayIndexError::InvalidInput("source ID"));
    }

    let manifest_count: Option<i64> = tx
        .query_row(
            "SELECT CASE WHEN typeof(retired_revision_count) = 'integer'
                              AND retired_revision_count >= 0
                         THEN retired_revision_count ELSE -1 END
             FROM agenturm_v3_replay_manifest
             WHERE source_id = ?1",
            [source_id],
            |row| row.get(0),
        )
        .optional()?;
    if manifest_count.is_some_and(|count| count < 0) {
        return Err(ReplayIndexError::CorruptState(
            "replay manifest revision count is negative",
        ));
    }

    let mut actual_count = 0i64;
    let mut has_records = false;
    let mut previous_block_last: Option<String> = None;
    {
        let sql = format!(
            "SELECT {BLOCK_COLUMNS} FROM agenturm_v3_replay_blocks
             WHERE source_id = ?1
             ORDER BY last_event_id COLLATE BINARY"
        );
        let mut statement = tx.prepare(&sql)?;
        let mut rows = statement.query([source_id])?;
        while let Some(row) = rows.next()? {
            let block = stored_block_from_raw((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
            ))?;
            if block.source_id != source_id {
                return Err(ReplayIndexError::CorruptState(
                    "replay block source does not match its scan",
                ));
            }
            if previous_block_last
                .as_ref()
                .is_some_and(|previous| previous >= &block.first_event_id)
            {
                return Err(ReplayIndexError::CorruptState(
                    "replay block locator ranges overlap",
                ));
            }
            decode_block(&block)?;
            actual_count = add_integrity_count(actual_count, block.record_count)?;
            has_records = true;
            previous_block_last = Some(block.last_event_id);
        }
    }

    let index = ReplayIndex { connection: tx };
    let mut previous_overflow_event: Option<String> = None;
    let mut previous_overflow_revision: Option<u32> = None;
    {
        let mut statement = tx.prepare(
            "SELECT CASE WHEN typeof(source_id) = 'text'
                              AND length(CAST(source_id AS BLOB)) BETWEEN 1 AND 96
                         THEN source_id ELSE '' END,
                    CASE WHEN typeof(event_id) = 'text'
                              AND length(CAST(event_id AS BLOB)) BETWEEN 1 AND 256
                         THEN event_id ELSE '' END,
                    CASE WHEN typeof(revision) = 'integer'
                              AND revision BETWEEN 0 AND 4294967295
                         THEN revision ELSE -1 END,
                    CASE WHEN typeof(event_digest) = 'blob'
                              AND length(event_digest) = 32
                         THEN event_digest ELSE NULL END
             FROM agenturm_v3_replay_overflow
             WHERE source_id = ?1
             ORDER BY event_id COLLATE BINARY, revision",
        )?;
        let mut rows = statement.query([source_id])?;
        while let Some(row) = rows.next()? {
            let row_source: String = row.get(0)?;
            let event_id: String = row.get(1)?;
            let revision: i64 = row.get(2)?;
            let event_digest: Option<Vec<u8>> = row.get(3)?;
            if row_source != source_id || !valid_identifier(&event_id, MAX_EVENT_ID_BYTES) {
                return Err(ReplayIndexError::CorruptState(
                    "overflow identity is outside its bounds",
                ));
            }
            let revision = u32::try_from(revision)
                .map_err(|_| ReplayIndexError::CorruptState("overflow revision is out of range"))?;
            exact_digest(
                event_digest
                    .as_deref()
                    .ok_or(ReplayIndexError::CorruptState(
                        "stored event digest is not exactly 32 bytes",
                    ))?,
            )?;

            if let Some(previous_event) = previous_overflow_event.as_deref()
                && (previous_event > event_id.as_str()
                    || (previous_event == event_id
                        && previous_overflow_revision.is_some_and(|prior| prior >= revision)))
            {
                return Err(ReplayIndexError::CorruptState(
                    "overflow revisions are not strictly ordered",
                ));
            }
            if previous_overflow_event.as_deref() != Some(event_id.as_str())
                && let Some(block) = index.next_block(source_id, &event_id)?
                && block.first_event_id <= event_id
            {
                let groups = decode_block(&block)?;
                if find_group(&groups, &event_id).is_some() {
                    return Err(ReplayIndexError::CorruptState(
                        "event revisions are split between replay storage tiers",
                    ));
                }
            }

            actual_count = add_integrity_count(actual_count, 1)?;
            has_records = true;
            previous_overflow_event = Some(event_id);
            previous_overflow_revision = Some(revision);
        }
    }

    match manifest_count {
        Some(expected) if expected == actual_count => Ok(()),
        Some(_) => Err(ReplayIndexError::CorruptState(
            "replay manifest revision count does not match stored records",
        )),
        None if has_records => Err(ReplayIndexError::CorruptState(
            "replay records are missing their manifest",
        )),
        None => Ok(()),
    }
}

fn add_integrity_count(current: i64, increment: usize) -> Result<i64, ReplayIndexError> {
    let increment = i64::try_from(increment)
        .map_err(|_| ReplayIndexError::CorruptState("replay revision count is out of range"))?;
    current
        .checked_add(increment)
        .ok_or(ReplayIndexError::CorruptState(
            "replay revision count overflowed",
        ))
}

/// Counts unique event IDs without retaining a source's full inventory. Used
/// by the v3 facade to validate its SQL-visible latest-revision projection.
#[allow(dead_code)]
pub(crate) fn unique_retired_event_count_in(
    tx: &Transaction<'_>,
    source_id: &str,
) -> Result<i64, ReplayIndexError> {
    let mut count = 0i64;
    let mut statement = tx.prepare(&format!(
        "SELECT {BLOCK_COLUMNS} FROM agenturm_v3_replay_blocks
          WHERE source_id = ?1
          ORDER BY last_event_id COLLATE BINARY"
    ))?;
    let mut rows = statement.query([source_id])?;
    while let Some(row) = rows.next()? {
        let block = stored_block_from_raw((
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
            row.get(5)?,
            row.get(6)?,
        ))?;
        count = add_integrity_count(count, decode_block(&block)?.len())?;
    }

    let mut previous_overflow_event: Option<String> = None;
    let mut statement = tx.prepare(
        "SELECT event_id FROM agenturm_v3_replay_overflow
          WHERE source_id = ?1
          ORDER BY event_id COLLATE BINARY, revision",
    )?;
    let mut rows = statement.query([source_id])?;
    while let Some(row) = rows.next()? {
        let event_id: String = row.get(0)?;
        if previous_overflow_event.as_deref() != Some(event_id.as_str()) {
            count = add_integrity_count(count, 1)?;
        }
        previous_overflow_event = Some(event_id);
    }
    Ok(count)
}

/// Returns the latest exact retired revision for correction-aware callers.
pub(crate) fn latest_retired_revision_in(
    tx: &Transaction<'_>,
    source_id: &str,
    event_id: &str,
) -> Result<Option<u32>, ReplayIndexError> {
    ReplayIndex { connection: tx }.latest_revision(source_id, event_id)
}

/// Exact newer-retired-revision predicate for correction-aware readers.
pub(crate) fn has_newer_retired_revision_in(
    tx: &Transaction<'_>,
    source_id: &str,
    event_id: &str,
    revision: u32,
) -> Result<bool, ReplayIndexError> {
    ReplayIndex { connection: tx }.has_newer_revision(source_id, event_id, revision)
}

/// Validates only the D06-owned objects. The orchestrator must separately
/// validate the complete v3 inventory and enforce the v3-only capability gate.
pub(crate) fn validate_schema(connection: &Connection) -> Result<(), ReplayIndexError> {
    let expected = [
        ("table", BLOCK_TABLE, BLOCK_TABLE_SQL),
        ("table", OVERFLOW_TABLE, OVERFLOW_TABLE_SQL),
        ("table", MANIFEST_TABLE, MANIFEST_TABLE_SQL),
    ];
    for (kind, name, sql) in expected {
        let stored: Option<String> = connection
            .query_row(
                "SELECT sql FROM sqlite_schema WHERE type = ?1 AND name = ?2",
                params![kind, name],
                |row| row.get(0),
            )
            .optional()?;
        if stored.as_deref() != Some(sql) {
            return Err(ReplayIndexError::SchemaMismatch);
        }
    }
    let mut statement = connection.prepare(
        "SELECT type, name FROM sqlite_schema
         WHERE name NOT LIKE 'sqlite_%'
           AND (name IN (?1, ?2, ?3) OR tbl_name IN (?1, ?2, ?3))
         ORDER BY type, name",
    )?;
    let objects = statement
        .query_map(
            params![BLOCK_TABLE, OVERFLOW_TABLE, MANIFEST_TABLE],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if objects
        != [
            ("table".to_owned(), BLOCK_TABLE.to_owned()),
            ("table".to_owned(), MANIFEST_TABLE.to_owned()),
            ("table".to_owned(), OVERFLOW_TABLE.to_owned()),
        ]
    {
        return Err(ReplayIndexError::SchemaMismatch);
    }
    Ok(())
}

const BLOCK_TABLE_SQL: &str = "CREATE TABLE agenturm_v3_replay_blocks (
    source_id TEXT NOT NULL COLLATE BINARY
        CHECK(length(CAST(source_id AS BLOB)) BETWEEN 1 AND 96),
    first_event_id TEXT NOT NULL COLLATE BINARY
        CHECK(length(CAST(first_event_id AS BLOB)) BETWEEN 1 AND 256),
    last_event_id TEXT NOT NULL COLLATE BINARY
        CHECK(length(CAST(last_event_id AS BLOB)) BETWEEN 1 AND 256),
    record_count INTEGER NOT NULL CHECK(record_count BETWEEN 1 AND 256),
    raw_length INTEGER NOT NULL CHECK(raw_length BETWEEN 1 AND 131072),
    frame_digest BLOB NOT NULL
        CHECK(typeof(frame_digest) = 'blob' AND length(frame_digest) = 32),
    frame BLOB NOT NULL
        CHECK(typeof(frame) = 'blob' AND length(frame) BETWEEN 1 AND 131072),
    PRIMARY KEY(source_id, last_event_id),
    CHECK(first_event_id <= last_event_id)
) WITHOUT ROWID";

const OVERFLOW_TABLE_SQL: &str = "CREATE TABLE agenturm_v3_replay_overflow (
    source_id TEXT NOT NULL COLLATE BINARY
        CHECK(length(CAST(source_id AS BLOB)) BETWEEN 1 AND 96),
    event_id TEXT NOT NULL COLLATE BINARY
        CHECK(length(CAST(event_id AS BLOB)) BETWEEN 1 AND 256),
    revision INTEGER NOT NULL CHECK(revision BETWEEN 0 AND 4294967295),
    event_digest BLOB NOT NULL
        CHECK(typeof(event_digest) = 'blob' AND length(event_digest) = 32),
    PRIMARY KEY(source_id, event_id, revision)
) WITHOUT ROWID";

const MANIFEST_TABLE_SQL: &str = "CREATE TABLE agenturm_v3_replay_manifest (
    source_id TEXT NOT NULL COLLATE BINARY
        CHECK(length(CAST(source_id AS BLOB)) BETWEEN 1 AND 96),
    retired_revision_count INTEGER NOT NULL CHECK(retired_revision_count >= 0),
    PRIMARY KEY(source_id)
) WITHOUT ROWID";

#[derive(Clone, Debug, Eq, PartialEq)]
struct EventGroup {
    event_id: String,
    revisions: Vec<(u32, [u8; 32])>,
}

#[derive(Debug)]
struct StoredBlock {
    source_id: String,
    first_event_id: String,
    last_event_id: String,
    record_count: usize,
    raw_length: usize,
    frame_digest: [u8; 32],
    frame: Vec<u8>,
}

#[derive(Debug)]
struct BlockRange {
    first_event_id: String,
    last_event_id: String,
}

type RawBlock = (
    String,
    String,
    String,
    i64,
    i64,
    Option<Vec<u8>>,
    Option<Vec<u8>>,
);

fn read_block<P: rusqlite::Params>(
    connection: &Connection,
    sql: &str,
    params: P,
) -> Result<Option<StoredBlock>, ReplayIndexError> {
    let raw: Option<RawBlock> = connection
        .query_row(sql, params, |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
            ))
        })
        .optional()?;
    raw.map(stored_block_from_raw).transpose()
}

fn stored_block_from_raw(raw: RawBlock) -> Result<StoredBlock, ReplayIndexError> {
    let (source_id, first, last, count, raw_length, digest, frame) = raw;
    let digest = digest.ok_or(ReplayIndexError::CorruptState(
        "replay frame digest is not exactly 32 bytes",
    ))?;
    let frame = frame.ok_or(ReplayIndexError::CorruptState(
        "compressed replay frame exceeds its bound",
    ))?;
    if !(1..=MAX_BLOCK_RECORDS as i64).contains(&count)
        || !(1..=MAX_FRAME_BYTES as i64).contains(&raw_length)
        || frame.is_empty()
        || frame.len() > MAX_FRAME_BYTES
        || first.is_empty()
        || last.is_empty()
        || first > last
        || !valid_identifier(&source_id, MAX_SOURCE_ID_BYTES)
        || !valid_identifier(&first, MAX_EVENT_ID_BYTES)
        || !valid_identifier(&last, MAX_EVENT_ID_BYTES)
    {
        return Err(ReplayIndexError::CorruptState(
            "replay block header is outside its bounds",
        ));
    }
    Ok(StoredBlock {
        source_id,
        first_event_id: first,
        last_event_id: last,
        record_count: count as usize,
        raw_length: raw_length as usize,
        frame_digest: exact_digest(&digest)?,
        frame,
    })
}

fn read_block_range<P: rusqlite::Params>(
    connection: &Connection,
    sql: &str,
    params: P,
) -> Result<Option<BlockRange>, ReplayIndexError> {
    let raw: Option<(String, String)> = connection
        .query_row(sql, params, |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    raw.map(|(first_event_id, last_event_id)| {
        if !valid_identifier(&first_event_id, MAX_EVENT_ID_BYTES)
            || !valid_identifier(&last_event_id, MAX_EVENT_ID_BYTES)
            || first_event_id > last_event_id
        {
            return Err(ReplayIndexError::CorruptState(
                "replay block locator is outside its bounds",
            ));
        }
        Ok(BlockRange {
            first_event_id,
            last_event_id,
        })
    })
    .transpose()
}

fn validate_identity(source_id: &str, event_id: &str) -> Result<(), ReplayIndexError> {
    if !valid_identifier(source_id, MAX_SOURCE_ID_BYTES) {
        return Err(ReplayIndexError::InvalidInput("source ID"));
    }
    if !valid_identifier(event_id, MAX_EVENT_ID_BYTES) {
        return Err(ReplayIndexError::InvalidInput("event ID"));
    }
    Ok(())
}

fn valid_identifier(value: &str, max_bytes: usize) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= max_bytes
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:/-".contains(byte))
}

fn exact_digest(value: &[u8]) -> Result<[u8; 32], ReplayIndexError> {
    value
        .try_into()
        .map_err(|_| ReplayIndexError::CorruptState("stored event digest is not exactly 32 bytes"))
}

fn compare_existing(
    event_id: &str,
    existing: [u8; 32],
    proposed: [u8; 32],
) -> Result<RecordOutcome, ReplayIndexError> {
    if existing == proposed {
        Ok(RecordOutcome::Replay)
    } else {
        Err(ReplayIndexError::EventConflict {
            event_id: event_id.to_owned(),
        })
    }
}

fn find_group<'groups>(
    groups: &'groups [EventGroup],
    event_id: &str,
) -> Option<&'groups EventGroup> {
    groups
        .binary_search_by(|group| group.event_id.as_str().cmp(event_id))
        .ok()
        .map(|index| &groups[index])
}

fn find_group_mut<'groups>(
    groups: &'groups mut [EventGroup],
    event_id: &str,
) -> Option<&'groups mut EventGroup> {
    groups
        .binary_search_by(|group| group.event_id.as_str().cmp(event_id))
        .ok()
        .map(|index| &mut groups[index])
}

fn insert_revision(group: &mut EventGroup, revision: u32, digest: [u8; 32]) {
    let index = group
        .revisions
        .binary_search_by_key(&revision, |(stored, _)| *stored)
        .unwrap_or_else(|index| index);
    group.revisions.insert(index, (revision, digest));
}

fn group_record_count(groups: &[EventGroup]) -> Result<usize, ReplayIndexError> {
    groups.iter().try_fold(0usize, |total, group| {
        total
            .checked_add(group.revisions.len())
            .ok_or(ReplayIndexError::CorruptState(
                "replay record count overflowed",
            ))
    })
}

fn balanced_split(groups: &[EventGroup]) -> Result<usize, ReplayIndexError> {
    for split in 1..groups.len() {
        let left = group_record_count(&groups[..split])?;
        let right = group_record_count(&groups[split..])?;
        if left <= MAX_BLOCK_RECORDS && right <= MAX_BLOCK_RECORDS {
            return Ok(split);
        }
    }
    Err(ReplayIndexError::CorruptState(
        "replay block cannot be split without dividing an event",
    ))
}

fn encode_frame(groups: &[EventGroup]) -> Result<Vec<u8>, ReplayIndexError> {
    if groups.is_empty() || groups.len() > MAX_BLOCK_RECORDS {
        return Err(ReplayIndexError::CorruptState(
            "replay frame event count is outside its bound",
        ));
    }
    let record_count = group_record_count(groups)?;
    if record_count == 0 || record_count > MAX_BLOCK_RECORDS {
        return Err(ReplayIndexError::CorruptState(
            "replay frame record count is outside its bound",
        ));
    }
    let mut output = Vec::with_capacity(FRAME_HEADER_BYTES + record_count * 40);
    output.extend_from_slice(FRAME_MAGIC);
    output.push(FRAME_VERSION);
    put_u16(&mut output, groups.len())?;
    let mut previous = &[][..];
    let mut previous_event: Option<&str> = None;
    for group in groups {
        validate_identity("frame-source", &group.event_id)?;
        if previous_event.is_some_and(|prior| prior >= group.event_id.as_str())
            || group.revisions.is_empty()
            || group.revisions.len() > MAX_BLOCK_RECORDS
        {
            return Err(ReplayIndexError::CorruptState(
                "replay frame groups are not canonical",
            ));
        }
        let event = group.event_id.as_bytes();
        let common = event
            .iter()
            .zip(previous)
            .take_while(|(left, right)| left == right)
            .count();
        let suffix = &event[common..];
        put_u16(&mut output, common)?;
        put_u16(&mut output, suffix.len())?;
        output.extend_from_slice(suffix);
        put_u16(&mut output, group.revisions.len())?;
        let mut previous_revision = None;
        for (revision, digest) in &group.revisions {
            if previous_revision.is_some_and(|prior| prior >= *revision) {
                return Err(ReplayIndexError::CorruptState(
                    "replay revisions are not strictly increasing",
                ));
            }
            output.extend_from_slice(&revision.to_le_bytes());
            output.extend_from_slice(digest);
            previous_revision = Some(*revision);
        }
        previous = event;
        previous_event = Some(&group.event_id);
    }
    if output.len() > MAX_FRAME_BYTES {
        return Err(ReplayIndexError::CorruptState(
            "uncompressed replay frame exceeds its bound",
        ));
    }
    Ok(output)
}

fn decode_block(block: &StoredBlock) -> Result<Vec<EventGroup>, ReplayIndexError> {
    if block.frame.len() > MAX_FRAME_BYTES
        || block.raw_length > MAX_FRAME_BYTES
        || Sha256::digest(&block.frame).as_slice() != block.frame_digest
    {
        return Err(ReplayIndexError::CorruptState(
            "replay frame digest or length is invalid",
        ));
    }
    let decoder = zstd::stream::read::Decoder::new(Cursor::new(&block.frame))
        .map_err(ReplayIndexError::Compression)?;
    let mut decoder = decoder;
    decoder
        .window_log_max(MAX_ZSTD_WINDOW_LOG)
        .map_err(ReplayIndexError::Compression)?;
    let mut raw = Vec::with_capacity(block.raw_length);
    decoder
        .take((MAX_FRAME_BYTES + 1) as u64)
        .read_to_end(&mut raw)
        .map_err(ReplayIndexError::Compression)?;
    if raw.len() != block.raw_length {
        return Err(ReplayIndexError::CorruptState(
            "decompressed replay frame length is invalid",
        ));
    }
    let groups = decode_frame(&raw)?;
    let count = group_record_count(&groups)?;
    if count != block.record_count
        || groups.first().map(|group| group.event_id.as_str())
            != Some(block.first_event_id.as_str())
        || groups.last().map(|group| group.event_id.as_str()) != Some(block.last_event_id.as_str())
    {
        return Err(ReplayIndexError::CorruptState(
            "replay frame does not match its exact locator header",
        ));
    }
    Ok(groups)
}

fn decode_frame(raw: &[u8]) -> Result<Vec<EventGroup>, ReplayIndexError> {
    if raw.len() < FRAME_HEADER_BYTES || &raw[..4] != FRAME_MAGIC || raw[4] != FRAME_VERSION {
        return Err(ReplayIndexError::CorruptState(
            "replay frame magic or version is invalid",
        ));
    }
    let mut reader = FrameReader {
        bytes: raw,
        cursor: 5,
    };
    let group_count = usize::from(reader.u16()?);
    if group_count == 0 || group_count > MAX_BLOCK_RECORDS {
        return Err(ReplayIndexError::CorruptState(
            "replay frame group count is outside its bound",
        ));
    }
    let mut groups = Vec::with_capacity(group_count);
    let mut previous = Vec::new();
    let mut total_records = 0usize;
    for _ in 0..group_count {
        let common = usize::from(reader.u16()?);
        let suffix_length = usize::from(reader.u16()?);
        if common > previous.len()
            || common
                .checked_add(suffix_length)
                .is_none_or(|length| length > MAX_EVENT_ID_BYTES)
        {
            return Err(ReplayIndexError::CorruptState(
                "replay frame event prefix is invalid",
            ));
        }
        let suffix = reader.take(suffix_length)?;
        let mut event = previous[..common].to_vec();
        event.extend_from_slice(suffix);
        let event_id = String::from_utf8(event.clone())
            .map_err(|_| ReplayIndexError::CorruptState("event ID is not UTF-8"))?;
        if !valid_identifier(&event_id, MAX_EVENT_ID_BYTES)
            || groups
                .last()
                .is_some_and(|prior: &EventGroup| prior.event_id >= event_id)
        {
            return Err(ReplayIndexError::CorruptState(
                "replay frame event identities are invalid or unordered",
            ));
        }
        let revision_count = usize::from(reader.u16()?);
        if revision_count == 0 || revision_count > MAX_BLOCK_RECORDS {
            return Err(ReplayIndexError::CorruptState(
                "replay frame revision count is outside its bound",
            ));
        }
        total_records =
            total_records
                .checked_add(revision_count)
                .ok_or(ReplayIndexError::CorruptState(
                    "replay frame record count overflowed",
                ))?;
        if total_records > MAX_BLOCK_RECORDS {
            return Err(ReplayIndexError::CorruptState(
                "replay frame record count exceeds its bound",
            ));
        }
        let mut revisions = Vec::with_capacity(revision_count);
        for _ in 0..revision_count {
            let revision = reader.u32()?;
            let digest: [u8; 32] = reader
                .take(32)?
                .try_into()
                .map_err(|_| ReplayIndexError::CorruptState("digest length is invalid"))?;
            if revisions
                .last()
                .is_some_and(|(prior, _): &(u32, [u8; 32])| *prior >= revision)
            {
                return Err(ReplayIndexError::CorruptState(
                    "replay frame revisions are not strictly increasing",
                ));
            }
            revisions.push((revision, digest));
        }
        groups.push(EventGroup {
            event_id,
            revisions,
        });
        previous = event;
    }
    if reader.cursor != raw.len() {
        return Err(ReplayIndexError::CorruptState(
            "replay frame has trailing bytes",
        ));
    }
    Ok(groups)
}

fn put_u16(output: &mut Vec<u8>, value: usize) -> Result<(), ReplayIndexError> {
    let value = u16::try_from(value)
        .map_err(|_| ReplayIndexError::CorruptState("frame field exceeds u16"))?;
    output.extend_from_slice(&value.to_le_bytes());
    Ok(())
}

struct FrameReader<'bytes> {
    bytes: &'bytes [u8],
    cursor: usize,
}

impl FrameReader<'_> {
    fn take(&mut self, length: usize) -> Result<&[u8], ReplayIndexError> {
        let end = self
            .cursor
            .checked_add(length)
            .filter(|end| *end <= self.bytes.len())
            .ok_or(ReplayIndexError::CorruptState(
                "replay frame ended before a field",
            ))?;
        let field = &self.bytes[self.cursor..end];
        self.cursor = end;
        Ok(field)
    }

    fn u16(&mut self) -> Result<u16, ReplayIndexError> {
        let bytes: [u8; 2] = self
            .take(2)?
            .try_into()
            .map_err(|_| ReplayIndexError::CorruptState("u16 field is invalid"))?;
        Ok(u16::from_le_bytes(bytes))
    }

    fn u32(&mut self) -> Result<u32, ReplayIndexError> {
        let bytes: [u8; 4] = self
            .take(4)?
            .try_into()
            .map_err(|_| ReplayIndexError::CorruptState("u32 field is invalid"))?;
        Ok(u32::from_le_bytes(bytes))
    }
}
