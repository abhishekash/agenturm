//! Durable local review state: acknowledged exception identities and
//! per-source last-seen cursors, kept in a private sidecar beside the history.
//!
//! The sidecar is deliberately separate from observations. Opening, reading
//! or writing bookmarks never mutates the observation archive. Keys are opaque,
//! bounded identities (source, session, worker, kind, anchor and revision); no
//! prompt text, paths or payloads belong in this state. Reads never create the
//! sidecar, updates are atomic and monotonic, older sidecars migrate additively,
//! and every write enforces bounded retention.

use crate::{MAX_EVENT_ID_BYTES, MAX_SESSION_KEY_BYTES, validate_identifier};
use agenturm_kernel::ExtensionId;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, Metadata, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const APPLICATION_ID: i64 = 0x4144_424b;
const SCHEMA_VERSION: i64 = 2;
const MAX_KIND_BYTES: usize = 64;
const MAX_ANCHOR_BYTES: usize = MAX_EVENT_ID_BYTES;
const MAX_LOOKUP_KEYS: usize = 512;

/// Default bound for retained reviewed exception keys.
pub const DEFAULT_MAX_REVIEWED_KEYS: usize = 4_096;
/// Default bound for retained per-source last-seen cursors.
pub const DEFAULT_MAX_SOURCE_CURSORS: usize = 512;
const HARD_MAX_REVIEWED_KEYS: usize = 16_384;
const HARD_MAX_SOURCE_CURSORS: usize = 4_096;

const V1_REVIEWED_SCHEMA: &str = "
    CREATE TABLE agenturm_decision_reviewed (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        history_binding BLOB NOT NULL CHECK (length(history_binding) = 32),
        source_id TEXT NOT NULL,
        session_id TEXT NOT NULL,
        worker_key TEXT NOT NULL,
        kind TEXT NOT NULL,
        anchor TEXT NOT NULL,
        revision INTEGER NOT NULL CHECK (revision >= 0),
        acknowledged_at_unix_ns INTEGER NOT NULL CHECK (acknowledged_at_unix_ns > 0),
        UNIQUE (history_binding, source_id, session_id, worker_key, kind, anchor, revision)
    );
    CREATE INDEX agenturm_decision_reviewed_by_history
        ON agenturm_decision_reviewed(history_binding, id DESC);";

const V2_CURSOR_SCHEMA: &str = "
    CREATE TABLE agenturm_decision_source_cursors (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        history_binding BLOB NOT NULL CHECK (length(history_binding) = 32),
        source_id TEXT NOT NULL,
        cursor INTEGER NOT NULL CHECK (cursor >= 0),
        updated_at_unix_ns INTEGER NOT NULL CHECK (updated_at_unix_ns > 0),
        UNIQUE (history_binding, source_id)
    );
    CREATE INDEX agenturm_decision_source_cursors_by_history
        ON agenturm_decision_source_cursors(history_binding, updated_at_unix_ns DESC, source_id);";

type Result<T> = std::result::Result<T, DecisionBookmarkError>;

/// Retention bounds enforced by every mutating operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecisionBookmarkBounds {
    pub max_reviewed_keys: usize,
    pub max_source_cursors: usize,
}

impl Default for DecisionBookmarkBounds {
    fn default() -> Self {
        Self {
            max_reviewed_keys: DEFAULT_MAX_REVIEWED_KEYS,
            max_source_cursors: DEFAULT_MAX_SOURCE_CURSORS,
        }
    }
}

impl DecisionBookmarkBounds {
    fn validate(self) -> Result<Self> {
        if !(1..=HARD_MAX_REVIEWED_KEYS).contains(&self.max_reviewed_keys)
            || !(1..=HARD_MAX_SOURCE_CURSORS).contains(&self.max_source_cursors)
        {
            return Err(DecisionBookmarkError::Invalid(
                "decision bookmark bounds are invalid",
            ));
        }
        Ok(self)
    }
}

/// An opaque, bounded exception identity. Callers must not place prompts,
/// paths, titles or payloads in any field; `anchor` is a stable identity token
/// such as an event/anchor identifier and `revision` its exact revision.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct DecisionBookmarkKey {
    pub source_id: ExtensionId,
    pub session_id: String,
    pub worker_id: Option<String>,
    pub kind: String,
    pub anchor: String,
    pub revision: u64,
}

impl DecisionBookmarkKey {
    pub fn new(
        source_id: ExtensionId,
        session_id: impl Into<String>,
        worker_id: Option<String>,
        kind: impl Into<String>,
        anchor: impl Into<String>,
        revision: u64,
    ) -> Result<Self> {
        let key = Self {
            source_id,
            session_id: session_id.into(),
            worker_id,
            kind: kind.into(),
            anchor: anchor.into(),
            revision,
        };
        validate_key(&key)?;
        Ok(key)
    }
}

/// A durable per-source last-seen cursor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceLastSeen {
    pub source_id: ExtensionId,
    pub cursor: u64,
    pub updated_at_unix_ns: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DecisionPruneReport {
    pub reviewed_removed: usize,
    pub cursors_removed: usize,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SourceInvalidation {
    pub reviewed_removed: usize,
    pub cursor_cleared: bool,
}

#[derive(Debug)]
pub enum DecisionBookmarkError {
    Invalid(&'static str),
    HistoryChanged,
    UnrecognizedState,
    ReadOnly,
    Io(io::Error),
    Sqlite(rusqlite::Error),
}

impl fmt::Display for DecisionBookmarkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => f.write_str(message),
            Self::HistoryChanged => {
                f.write_str("the history file changed since the bookmark state was opened")
            }
            Self::UnrecognizedState => {
                f.write_str("the bookmark file is not a recognized Agenturm decision state")
            }
            Self::ReadOnly => f.write_str("the decision bookmark state is read-only"),
            Self::Io(error) => error.fmt(f),
            Self::Sqlite(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for DecisionBookmarkError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Sqlite(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for DecisionBookmarkError {
    fn from(error: io::Error) -> Self {
        if error.kind() == io::ErrorKind::PermissionDenied {
            Self::ReadOnly
        } else {
            Self::Io(error)
        }
    }
}

impl From<rusqlite::Error> for DecisionBookmarkError {
    fn from(error: rusqlite::Error) -> Self {
        if let rusqlite::Error::SqliteFailure(code, _) = &error
            && code.code == rusqlite::ErrorCode::ReadOnly
        {
            return Self::ReadOnly;
        }
        Self::Sqlite(error)
    }
}

/// Private local review state bound to one history file. A separate SQLite
/// sidecar next to the history keeps collector writes and observations out of
/// UI state. Opening and reading never create the sidecar; the first explicit
/// acknowledgement or cursor advance does.
pub struct DecisionBookmarks {
    history: PathBuf,
    state: PathBuf,
    binding: [u8; 32],
    bounds: DecisionBookmarkBounds,
}

impl DecisionBookmarks {
    pub fn open(history_path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_bounds(history_path, DecisionBookmarkBounds::default())
    }

    pub fn open_with_bounds(
        history_path: impl AsRef<Path>,
        bounds: DecisionBookmarkBounds,
    ) -> Result<Self> {
        let bounds = bounds.validate()?;
        let history = history_path.as_ref().canonicalize()?;
        let binding = history_binding(&history)?;
        let mut state = history.as_os_str().to_owned();
        state.push(".decision_bookmarks.sqlite");
        Ok(Self {
            history,
            state: PathBuf::from(state),
            binding,
            bounds,
        })
    }

    pub fn bounds(&self) -> DecisionBookmarkBounds {
        self.bounds
    }

    /// Whether this exact exception identity is acknowledged. A later
    /// occurrence with a new anchor or revision is a different key.
    pub fn is_acknowledged(&self, key: &DecisionBookmarkKey) -> Result<bool> {
        validate_key(key)?;
        let found = self.acknowledged(std::slice::from_ref(key))?;
        Ok(found.contains(key))
    }

    /// Looks up acknowledged keys in one consistent read. Missing keys are
    /// omitted. The lookup is bounded by `MAX_LOOKUP_KEYS`.
    pub fn acknowledged(
        &self,
        keys: &[DecisionBookmarkKey],
    ) -> Result<BTreeSet<DecisionBookmarkKey>> {
        if keys.len() > MAX_LOOKUP_KEYS {
            return Err(DecisionBookmarkError::Invalid(
                "decision bookmark lookup exceeds its limit",
            ));
        }
        for key in keys {
            validate_key(key)?;
        }
        let mut found = BTreeSet::new();
        if keys.is_empty() {
            return Ok(found);
        }
        self.read(BTreeSet::new(), |connection, _| {
            let mut query = connection.prepare_cached(
                "SELECT EXISTS(
                     SELECT 1 FROM agenturm_decision_reviewed
                     WHERE history_binding = ?1 AND source_id = ?2 AND session_id = ?3
                       AND worker_key = ?4 AND kind = ?5 AND anchor = ?6 AND revision = ?7
                 )",
            )?;
            for key in keys {
                let present = query.query_row(
                    params![
                        self.binding,
                        key.source_id.as_str(),
                        key.session_id,
                        key.worker_id.as_deref().unwrap_or(""),
                        key.kind,
                        key.anchor,
                        to_i64(key.revision, "decision bookmark revision")?,
                    ],
                    |row| row.get::<_, bool>(0),
                )?;
                if present {
                    found.insert(key.clone());
                }
            }
            Ok(found)
        })
    }

    /// Durably acknowledges one exact reviewed exception identity. Repeating
    /// the same acknowledgement is an idempotent no-op. Returns whether a new
    /// key was stored.
    pub fn acknowledge(&self, key: &DecisionBookmarkKey) -> Result<bool> {
        validate_key(key)?;
        let now = now_unix_ns()?;
        self.write_current(|connection| {
            let changed = connection.execute(
                "INSERT INTO agenturm_decision_reviewed
                    (history_binding, source_id, session_id, worker_key, kind, anchor,
                     revision, acknowledged_at_unix_ns)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT (history_binding, source_id, session_id, worker_key, kind,
                              anchor, revision) DO NOTHING",
                params![
                    self.binding,
                    key.source_id.as_str(),
                    key.session_id,
                    key.worker_id.as_deref().unwrap_or(""),
                    key.kind,
                    key.anchor,
                    to_i64(key.revision, "decision bookmark revision")?,
                    to_i64(now, "decision bookmark timestamp")?,
                ],
            )?;
            prune_reviewed(connection, &self.binding, self.bounds.max_reviewed_keys)?;
            Ok(changed != 0)
        })
    }

    /// Revokes one acknowledgement. Removing a missing key is a no-op and does
    /// not create a missing sidecar.
    pub fn revoke(&self, key: &DecisionBookmarkKey) -> Result<bool> {
        validate_key(key)?;
        self.modify_existing(false, |connection, _| {
            let changed = connection.execute(
                "DELETE FROM agenturm_decision_reviewed
                 WHERE history_binding = ?1 AND source_id = ?2 AND session_id = ?3
                   AND worker_key = ?4 AND kind = ?5 AND anchor = ?6 AND revision = ?7",
                params![
                    self.binding,
                    key.source_id.as_str(),
                    key.session_id,
                    key.worker_id.as_deref().unwrap_or(""),
                    key.kind,
                    key.anchor,
                    to_i64(key.revision, "decision bookmark revision")?,
                ],
            )?;
            Ok(changed != 0)
        })
    }

    /// Revokes every acknowledgement for this history. Cursors are unchanged.
    pub fn revoke_all(&self) -> Result<usize> {
        self.modify_existing(0, |connection, _| {
            Ok(connection.execute(
                "DELETE FROM agenturm_decision_reviewed WHERE history_binding = ?1",
                [&self.binding],
            )?)
        })
    }

    /// Invalidates all review state for one exact source (its acknowledged
    /// exception keys and its last-seen cursor) atomically.
    pub fn invalidate_source(&self, source_id: &ExtensionId) -> Result<SourceInvalidation> {
        self.modify_existing(SourceInvalidation::default(), |connection, version| {
            let reviewed_removed = connection.execute(
                "DELETE FROM agenturm_decision_reviewed
                 WHERE history_binding = ?1 AND source_id = ?2",
                params![self.binding, source_id.as_str()],
            )?;
            let cursor_cleared = if version >= 2 {
                connection.execute(
                    "DELETE FROM agenturm_decision_source_cursors
                     WHERE history_binding = ?1 AND source_id = ?2",
                    params![self.binding, source_id.as_str()],
                )? != 0
            } else {
                false
            };
            Ok(SourceInvalidation {
                reviewed_removed,
                cursor_cleared,
            })
        })
    }

    /// Atomically advances the per-source last-seen cursor. Lower or equal
    /// cursors are ignored, so concurrent clients can never move it backwards.
    /// Returns whether the stored cursor advanced.
    pub fn advance_last_seen(&self, source_id: &ExtensionId, cursor: u64) -> Result<bool> {
        let cursor = to_i64(cursor, "decision bookmark cursor")?;
        let now = to_i64(now_unix_ns()?, "decision bookmark timestamp")?;
        self.write_current(|connection| {
            let changed = connection.execute(
                "INSERT INTO agenturm_decision_source_cursors
                    (history_binding, source_id, cursor, updated_at_unix_ns)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (history_binding, source_id) DO UPDATE SET
                    cursor = excluded.cursor,
                    updated_at_unix_ns = excluded.updated_at_unix_ns
                 WHERE excluded.cursor > agenturm_decision_source_cursors.cursor",
                params![self.binding, source_id.as_str(), cursor, now],
            )?;
            prune_cursors(connection, &self.binding, self.bounds.max_source_cursors)?;
            Ok(changed != 0)
        })
    }

    /// Returns the last-seen cursor for one source, if one is stored.
    pub fn last_seen_cursor(&self, source_id: &ExtensionId) -> Result<Option<SourceLastSeen>> {
        let mut cursors = self.last_seen_cursors(std::slice::from_ref(source_id))?;
        Ok(cursors.remove(source_id))
    }

    /// Bounded lookup of per-source last-seen cursors in one consistent read.
    pub fn last_seen_cursors(
        &self,
        source_ids: &[ExtensionId],
    ) -> Result<BTreeMap<ExtensionId, SourceLastSeen>> {
        if source_ids.len() > MAX_LOOKUP_KEYS {
            return Err(DecisionBookmarkError::Invalid(
                "decision bookmark cursor lookup exceeds its limit",
            ));
        }
        let mut cursors = BTreeMap::new();
        if source_ids.is_empty() {
            return Ok(cursors);
        }
        self.read(BTreeMap::new(), |connection, version| {
            if version < 2 {
                return Ok(cursors);
            }
            let mut query = connection.prepare_cached(
                "SELECT cursor, updated_at_unix_ns
                 FROM agenturm_decision_source_cursors
                 WHERE history_binding = ?1 AND source_id = ?2",
            )?;
            for source_id in source_ids {
                let row = query
                    .query_row(params![self.binding, source_id.as_str()], |row| {
                        Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
                    })
                    .optional()?;
                if let Some((cursor, updated_at_unix_ns)) = row {
                    let cursor = u64::try_from(cursor)
                        .map_err(|_| DecisionBookmarkError::UnrecognizedState)?;
                    cursors.insert(
                        source_id.clone(),
                        SourceLastSeen {
                            source_id: source_id.clone(),
                            cursor,
                            updated_at_unix_ns: u64::try_from(updated_at_unix_ns)
                                .map_err(|_| DecisionBookmarkError::UnrecognizedState)?,
                        },
                    );
                }
            }
            Ok(cursors)
        })
    }

    /// Applies the configured bounds immediately and reports what was pruned.
    /// Reading or opening never prunes; mutating writes prune automatically.
    pub fn prune(&self) -> Result<DecisionPruneReport> {
        self.modify_existing(DecisionPruneReport::default(), |connection, version| {
            let reviewed_removed =
                prune_reviewed(connection, &self.binding, self.bounds.max_reviewed_keys)?;
            let cursors_removed = if version >= 2 {
                prune_cursors(connection, &self.binding, self.bounds.max_source_cursors)?
            } else {
                0
            };
            Ok(DecisionPruneReport {
                reviewed_removed,
                cursors_removed,
            })
        })
    }

    fn read<T>(&self, empty: T, action: impl FnOnce(&Connection, i64) -> Result<T>) -> Result<T> {
        self.verify_history()?;
        let Some(mut connection) = self.connect(false)? else {
            return Ok(empty);
        };
        let transaction = connection.transaction()?;
        let Some(version) = state_version(&transaction)? else {
            return Err(DecisionBookmarkError::UnrecognizedState);
        };
        let value = action(&transaction, version)?;
        self.verify_history()?;
        transaction.commit()?;
        Ok(value)
    }

    /// Applies a mutation to an existing sidecar without creating or migrating
    /// it. Used by revoke/invalidation/prune so older read-only state is never
    /// rewritten just to remove or inspect it.
    fn modify_existing<T>(
        &self,
        missing: T,
        action: impl FnOnce(&Connection, i64) -> Result<T>,
    ) -> Result<T> {
        self.verify_history()?;
        let Some(mut connection) = self.connect(true)? else {
            return Ok(missing);
        };
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(version) = state_version(&transaction)? else {
            return Err(DecisionBookmarkError::UnrecognizedState);
        };
        let value = action(&transaction, version)?;
        self.verify_history()?;
        transaction.commit()?;
        Ok(value)
    }

    /// Applies an acknowledging or cursor mutation, creating the private
    /// sidecar on first use and migrating older sidecar schemas additively.
    fn write_current<T>(&self, action: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.verify_history()?;
        let created = create_private_state(&self.state)?;
        let outcome = (|| {
            let Some(mut connection) = self.connect(true)? else {
                return Err(DecisionBookmarkError::UnrecognizedState);
            };
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            match state_version(&transaction)? {
                None => {
                    if !created && file_len(&self.state) > 0 {
                        return Err(DecisionBookmarkError::UnrecognizedState);
                    }
                    create_current_schema(&transaction)?;
                }
                Some(version) if version < SCHEMA_VERSION => {
                    migrate_to_current(&transaction, version)?
                }
                Some(_) => {}
            }
            let value = action(&transaction)?;
            self.verify_history()?;
            transaction.commit()?;
            Ok(value)
        })();
        if outcome.is_err() && created && file_len(&self.state) == 0 {
            let _ = fs::remove_file(&self.state);
        }
        outcome
    }

    fn verify_history(&self) -> Result<()> {
        if history_binding(&self.history)? != self.binding {
            return Err(DecisionBookmarkError::HistoryChanged);
        }
        Ok(())
    }

    fn connect(&self, write: bool) -> Result<Option<Connection>> {
        self.verify_history()?;
        let metadata = match fs::symlink_metadata(&self.state) {
            Ok(metadata) if metadata.is_file() => metadata,
            Ok(_) => return Err(DecisionBookmarkError::UnrecognizedState),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.nlink() != 1 || metadata.mode() & 0o077 != 0 {
                return Err(DecisionBookmarkError::UnrecognizedState);
            }
            if write && metadata.mode() & 0o200 == 0 {
                return Err(DecisionBookmarkError::ReadOnly);
            }
        }
        #[cfg(not(unix))]
        let _ = &metadata;
        let mode = if write {
            OpenFlags::SQLITE_OPEN_READ_WRITE
        } else {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        };
        let connection =
            Connection::open_with_flags(&self.state, mode | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
        connection.busy_timeout(Duration::from_millis(500))?;
        if write {
            connection.pragma_update(None, "secure_delete", true)?;
        }
        Ok(Some(connection))
    }
}

fn validate_key(key: &DecisionBookmarkKey) -> Result<()> {
    validate_identifier(&key.session_id, MAX_SESSION_KEY_BYTES, "session ID").map_err(|_| {
        DecisionBookmarkError::Invalid("decision bookmark session identity is invalid")
    })?;
    if let Some(worker_id) = &key.worker_id {
        validate_identifier(worker_id, MAX_SESSION_KEY_BYTES, "worker ID").map_err(|_| {
            DecisionBookmarkError::Invalid("decision bookmark worker identity is invalid")
        })?;
    }
    validate_identifier(&key.kind, MAX_KIND_BYTES, "decision bookmark kind")
        .map_err(|_| DecisionBookmarkError::Invalid("decision bookmark kind is invalid"))?;
    validate_identifier(&key.anchor, MAX_ANCHOR_BYTES, "decision bookmark anchor")
        .map_err(|_| DecisionBookmarkError::Invalid("decision bookmark anchor is invalid"))?;
    to_i64(key.revision, "decision bookmark revision")?;
    Ok(())
}

fn to_i64(value: u64, label: &'static str) -> Result<i64> {
    i64::try_from(value).map_err(|_| DecisionBookmarkError::Invalid(label))
}

fn now_unix_ns() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| u64::try_from(elapsed.as_nanos()).ok())
        .filter(|now| *now > 0 && *now <= i64::MAX as u64)
        .ok_or(DecisionBookmarkError::Invalid(
            "cannot timestamp decision bookmark state",
        ))
}

fn prune_reviewed(connection: &Connection, binding: &[u8; 32], limit: usize) -> Result<usize> {
    Ok(connection.execute(
        "DELETE FROM agenturm_decision_reviewed
         WHERE history_binding = ?1 AND id NOT IN (
             SELECT id FROM agenturm_decision_reviewed
             WHERE history_binding = ?1 ORDER BY id DESC LIMIT ?2
         )",
        params![binding, limit as i64],
    )?)
}

fn prune_cursors(connection: &Connection, binding: &[u8; 32], limit: usize) -> Result<usize> {
    Ok(connection.execute(
        "DELETE FROM agenturm_decision_source_cursors
         WHERE history_binding = ?1 AND id NOT IN (
             SELECT id FROM agenturm_decision_source_cursors
             WHERE history_binding = ?1
             ORDER BY updated_at_unix_ns DESC, source_id ASC LIMIT ?2
         )",
        params![binding, limit as i64],
    )?)
}

fn state_version(connection: &Connection) -> Result<Option<i64>> {
    let application_id = connection.pragma_query_value(None, "application_id", |row| row.get(0))?;
    let version = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    match (application_id, version) {
        (APPLICATION_ID, 1..=SCHEMA_VERSION) => Ok(Some(version)),
        (0, 0) => {
            let has_schema =
                connection.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema)", [], |row| {
                    row.get::<_, bool>(0)
                })?;
            if has_schema {
                Err(DecisionBookmarkError::UnrecognizedState)
            } else {
                Ok(None)
            }
        }
        _ => Err(DecisionBookmarkError::UnrecognizedState),
    }
}

fn create_current_schema(connection: &Connection) -> Result<()> {
    connection.execute_batch(V1_REVIEWED_SCHEMA)?;
    connection.execute_batch(V2_CURSOR_SCHEMA)?;
    connection.pragma_update(None, "application_id", APPLICATION_ID)?;
    connection.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    Ok(())
}

fn migrate_to_current(connection: &Connection, version: i64) -> Result<()> {
    if version < 2 {
        connection.execute_batch(V2_CURSOR_SCHEMA)?;
    }
    connection.pragma_update(None, "application_id", APPLICATION_ID)?;
    connection.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    Ok(())
}

fn create_private_state(path: &Path) -> Result<bool> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn file_len(path: &Path) -> u64 {
    fs::symlink_metadata(path)
        .map(|metadata| metadata.len())
        .unwrap_or(0)
}

fn history_binding(path: &Path) -> Result<[u8; 32]> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() {
        return Err(DecisionBookmarkError::Invalid(
            "decision bookmark history must be a regular file",
        ));
    }
    let mut hash = Sha256::new();
    hash.update(b"agenturm-decision-bookmarks-history-v1");
    bind_file_identity(&mut hash, &metadata)?;
    Ok(hash.finalize().into())
}

fn bind_file_identity(hash: &mut Sha256, metadata: &Metadata) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        hash.update(metadata.dev().to_be_bytes());
        hash.update(metadata.ino().to_be_bytes());
    }
    match metadata.created() {
        Ok(created) => {
            let elapsed = created.duration_since(UNIX_EPOCH).unwrap_or_default();
            hash.update(elapsed.as_nanos().to_be_bytes());
        }
        #[cfg(unix)]
        Err(_) => {}
        #[cfg(not(unix))]
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Store;
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier};
    use std::thread;

    fn key(
        source: &str,
        session: &str,
        worker: Option<&str>,
        kind: &str,
        anchor: &str,
        revision: u64,
    ) -> DecisionBookmarkKey {
        DecisionBookmarkKey::new(
            ExtensionId::parse(source).unwrap(),
            session,
            worker.map(str::to_owned),
            kind,
            anchor,
            revision,
        )
        .unwrap()
    }

    fn sidecar(scratch: &Scratch) -> PathBuf {
        scratch.0.join("history.sqlite.decision_bookmarks.sqlite")
    }

    fn write_private(path: &Path, bytes: &[u8]) {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(path).unwrap();
        file.write_all(bytes).unwrap();
    }

    fn tick() {
        thread::sleep(Duration::from_millis(5));
    }

    #[test]
    fn reviews_and_cursors_restart_durably_without_touching_history() {
        let scratch = Scratch::new();
        let history = scratch.0.join("history.sqlite");
        drop(Store::open(&history).unwrap());
        let archive_before = fs::read(&history).unwrap();
        let sidecar = sidecar(&scratch);

        let ledger = DecisionBookmarks::open(&history).unwrap();
        assert_eq!(ledger.bounds(), DecisionBookmarkBounds::default());
        assert!(!sidecar.exists());
        let codex = ExtensionId::parse("harness.codex").unwrap();
        let fact = key(
            "harness.codex",
            "shared-session",
            Some("worker-1"),
            "recorded_check_failed",
            "fact:event-1",
            2,
        );
        let coverage = key(
            "harness.codex",
            "shared-session",
            None,
            "incomplete_capture_coverage",
            "coverage:turn-4",
            0,
        );
        assert!(!ledger.is_acknowledged(&fact).unwrap());
        assert!(
            ledger
                .acknowledged(&[fact.clone(), coverage.clone()])
                .unwrap()
                .is_empty()
        );
        assert!(ledger.last_seen_cursor(&codex).unwrap().is_none());
        assert!(!sidecar.exists());

        assert!(ledger.acknowledge(&fact).unwrap());
        assert!(!ledger.acknowledge(&fact).unwrap());
        assert!(ledger.acknowledge(&coverage).unwrap());
        assert!(ledger.advance_last_seen(&codex, 5).unwrap());
        assert!(!ledger.advance_last_seen(&codex, 5).unwrap());
        assert!(!ledger.advance_last_seen(&codex, 4).unwrap());
        assert!(ledger.advance_last_seen(&codex, 6).unwrap());
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let metadata = fs::symlink_metadata(&sidecar).unwrap();
            assert_eq!(metadata.nlink(), 1);
            assert_eq!(metadata.mode() & 0o777, 0o600);
        }
        drop(ledger);

        let reopened = DecisionBookmarks::open(&history).unwrap();
        assert_eq!(
            reopened
                .acknowledged(&[fact.clone(), coverage.clone()])
                .unwrap(),
            BTreeSet::from([fact, coverage])
        );
        assert_eq!(
            reopened.last_seen_cursor(&codex).unwrap().unwrap().cursor,
            6
        );
        assert_eq!(fs::read(&history).unwrap(), archive_before);
        drop(Store::open_read_only(&history).unwrap());
    }

    #[test]
    fn two_clients_keep_monotonic_cursors_and_exact_membership() {
        let scratch = Scratch::new();
        let history = scratch.0.join("history.sqlite");
        drop(Store::open(&history).unwrap());
        let first = DecisionBookmarks::open(&history).unwrap();
        let second = DecisionBookmarks::open(&history).unwrap();
        let codex = ExtensionId::parse("harness.codex").unwrap();
        let fact = key(
            "harness.codex",
            "shared-session",
            None,
            "pending_request",
            "fact:event-1",
            1,
        );

        assert!(first.advance_last_seen(&codex, 10).unwrap());
        assert_eq!(second.last_seen_cursor(&codex).unwrap().unwrap().cursor, 10);
        assert!(!second.advance_last_seen(&codex, 7).unwrap());
        assert!(second.advance_last_seen(&codex, 12).unwrap());
        assert_eq!(first.last_seen_cursor(&codex).unwrap().unwrap().cursor, 12);
        assert!(first.acknowledge(&fact).unwrap());
        assert!(second.is_acknowledged(&fact).unwrap());
        assert!(second.revoke(&fact).unwrap());
        assert!(!first.is_acknowledged(&fact).unwrap());
        assert!(first.acknowledge(&fact).unwrap());
        assert!(second.is_acknowledged(&fact).unwrap());

        let barrier = Arc::new(Barrier::new(2));
        let handle_a = {
            let history = history.clone();
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                let ledger = DecisionBookmarks::open(&history).unwrap();
                let source = ExtensionId::parse("harness.codex").unwrap();
                barrier.wait();
                for cursor in 1..=10u64 {
                    ledger.advance_last_seen(&source, cursor).unwrap();
                }
            })
        };
        let handle_b = {
            let history = history.clone();
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                let ledger = DecisionBookmarks::open(&history).unwrap();
                let source = ExtensionId::parse("harness.codex").unwrap();
                barrier.wait();
                for cursor in 11..=20u64 {
                    ledger.advance_last_seen(&source, cursor).unwrap();
                }
            })
        };
        handle_a.join().unwrap();
        handle_b.join().unwrap();
        let reopened = DecisionBookmarks::open(&history).unwrap();
        assert_eq!(
            reopened.last_seen_cursor(&codex).unwrap().unwrap().cursor,
            20
        );
        assert!(!reopened.advance_last_seen(&codex, 19).unwrap());

        let race_barrier = Arc::new(Barrier::new(2));
        let race_key = key(
            "harness.codex",
            "shared-session",
            None,
            "pending_request",
            "fact:race-event",
            1,
        );
        let racer = {
            let history = history.clone();
            let barrier = Arc::clone(&race_barrier);
            let key = race_key.clone();
            thread::spawn(move || {
                let ledger = DecisionBookmarks::open(&history).unwrap();
                barrier.wait();
                ledger.acknowledge(&key).unwrap()
            })
        };
        let winner = {
            let history = history.clone();
            let barrier = Arc::clone(&race_barrier);
            let key = race_key.clone();
            thread::spawn(move || {
                let ledger = DecisionBookmarks::open(&history).unwrap();
                barrier.wait();
                ledger.acknowledge(&key).unwrap()
            })
        };
        let racer = racer.join().unwrap();
        let winner = winner.join().unwrap();
        assert_ne!(racer, winner);
        assert!(reopened.is_acknowledged(&race_key).unwrap());
    }

    #[test]
    fn damaged_state_is_rejected_without_mutating_archive_or_sidecar() {
        let scratch = Scratch::new();
        let history = scratch.0.join("history.sqlite");
        drop(Store::open(&history).unwrap());
        let archive_before = fs::read(&history).unwrap();
        let state = sidecar(&scratch);
        let fact = key(
            "harness.codex",
            "shared-session",
            None,
            "pending_request",
            "fact:event-1",
            1,
        );
        let codex = ExtensionId::parse("harness.codex").unwrap();

        write_private(&state, b"not a sqlite database");
        let damaged_bytes = fs::read(&state).unwrap();
        let ledger = DecisionBookmarks::open(&history).unwrap();
        assert!(ledger.is_acknowledged(&fact).is_err());
        assert!(ledger.acknowledge(&fact).is_err());
        assert!(ledger.last_seen_cursor(&codex).is_err());
        assert!(ledger.advance_last_seen(&codex, 1).is_err());
        assert!(ledger.revoke(&fact).is_err());
        assert_eq!(fs::read(&state).unwrap(), damaged_bytes);

        fs::remove_file(&state).unwrap();
        assert!(create_private_state(&state).unwrap());
        {
            let connection = Connection::open(&state).unwrap();
            connection.execute_batch(V1_REVIEWED_SCHEMA).unwrap();
            connection
                .pragma_update(None, "application_id", APPLICATION_ID + 1)
                .unwrap();
            connection
                .pragma_update(None, "user_version", SCHEMA_VERSION)
                .unwrap();
        }
        let wrong_app_bytes = fs::read(&state).unwrap();
        let ledger = DecisionBookmarks::open(&history).unwrap();
        assert!(matches!(
            ledger.is_acknowledged(&fact),
            Err(DecisionBookmarkError::UnrecognizedState)
        ));
        assert!(matches!(
            ledger.acknowledge(&fact),
            Err(DecisionBookmarkError::UnrecognizedState)
        ));
        assert_eq!(fs::read(&state).unwrap(), wrong_app_bytes);

        fs::remove_file(&state).unwrap();
        let ledger = DecisionBookmarks::open(&history).unwrap();
        assert!(ledger.acknowledge(&fact).unwrap());
        drop(ledger);
        {
            let connection = Connection::open(&state).unwrap();
            connection.pragma_update(None, "user_version", 99).unwrap();
        }
        let future_bytes = fs::read(&state).unwrap();
        let ledger = DecisionBookmarks::open(&history).unwrap();
        assert!(matches!(
            ledger.is_acknowledged(&fact),
            Err(DecisionBookmarkError::UnrecognizedState)
        ));
        assert!(matches!(
            ledger.revoke(&fact),
            Err(DecisionBookmarkError::UnrecognizedState)
        ));
        assert_eq!(fs::read(&state).unwrap(), future_bytes);

        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            let original = fs::symlink_metadata(&state).unwrap();
            fs::set_permissions(&state, fs::Permissions::from_mode(0o644)).unwrap();
            let ledger = DecisionBookmarks::open(&history).unwrap();
            assert!(matches!(
                ledger.is_acknowledged(&fact),
                Err(DecisionBookmarkError::UnrecognizedState)
            ));
            fs::set_permissions(&state, fs::Permissions::from_mode(original.mode() & 0o777))
                .unwrap();
        }
        assert_eq!(fs::read(&history).unwrap(), archive_before);
    }

    #[cfg(unix)]
    #[test]
    fn read_only_state_reads_without_mutation_and_reports_read_only_writes() {
        use std::os::unix::fs::PermissionsExt;

        let scratch = Scratch::new();
        let history = scratch.0.join("history.sqlite");
        drop(Store::open(&history).unwrap());
        let state = sidecar(&scratch);
        let codex = ExtensionId::parse("harness.codex").unwrap();
        let fact = key(
            "harness.codex",
            "shared-session",
            None,
            "pending_request",
            "fact:event-1",
            1,
        );
        let next = key(
            "harness.codex",
            "shared-session",
            None,
            "pending_request",
            "fact:event-2",
            1,
        );
        let ledger = DecisionBookmarks::open(&history).unwrap();
        assert!(ledger.acknowledge(&fact).unwrap());
        assert!(ledger.advance_last_seen(&codex, 7).unwrap());
        drop(ledger);

        let state_bytes = fs::read(&state).unwrap();
        let archive_bytes = fs::read(&history).unwrap();
        fs::set_permissions(&state, fs::Permissions::from_mode(0o400)).unwrap();
        fs::set_permissions(&history, fs::Permissions::from_mode(0o444)).unwrap();

        let reopened = DecisionBookmarks::open(&history).unwrap();
        assert!(reopened.is_acknowledged(&fact).unwrap());
        assert_eq!(
            reopened.last_seen_cursor(&codex).unwrap().unwrap().cursor,
            7
        );
        assert!(matches!(
            reopened.acknowledge(&next),
            Err(DecisionBookmarkError::ReadOnly)
        ));
        assert!(matches!(
            reopened.advance_last_seen(&codex, 8),
            Err(DecisionBookmarkError::ReadOnly)
        ));
        assert!(matches!(
            reopened.revoke(&fact),
            Err(DecisionBookmarkError::ReadOnly)
        ));
        assert!(matches!(
            reopened.prune(),
            Err(DecisionBookmarkError::ReadOnly)
        ));
        assert_eq!(fs::read(&state).unwrap(), state_bytes);
        assert_eq!(fs::read(&history).unwrap(), archive_bytes);
        assert!(reopened.is_acknowledged(&fact).unwrap());

        fs::set_permissions(&state, fs::Permissions::from_mode(0o600)).unwrap();
        fs::set_permissions(&history, fs::Permissions::from_mode(0o600)).unwrap();
    }

    #[test]
    fn new_occurrence_after_acknowledgment_stays_unreviewed() {
        let scratch = Scratch::new();
        let history = scratch.0.join("history.sqlite");
        drop(Store::open(&history).unwrap());
        let ledger = DecisionBookmarks::open(&history).unwrap();
        let original = key(
            "harness.codex",
            "shared-session",
            Some("worker-1"),
            "recorded_tool_failed",
            "fact:event-1",
            1,
        );
        let later_revision = key(
            "harness.codex",
            "shared-session",
            Some("worker-1"),
            "recorded_tool_failed",
            "fact:event-1",
            2,
        );
        let other_worker = key(
            "harness.codex",
            "shared-session",
            Some("worker-2"),
            "recorded_tool_failed",
            "fact:event-1",
            1,
        );
        let other_kind = key(
            "harness.codex",
            "shared-session",
            Some("worker-1"),
            "recorded_check_failed",
            "fact:event-1",
            1,
        );
        let other_source = key(
            "harness.pi",
            "shared-session",
            Some("worker-1"),
            "recorded_tool_failed",
            "fact:event-1",
            1,
        );
        let coverage = key(
            "harness.codex",
            "shared-session",
            Some("worker-1"),
            "recorded_tool_failed",
            "coverage:turn-1",
            1,
        );

        assert!(ledger.acknowledge(&original).unwrap());
        for distinct in [
            &later_revision,
            &other_worker,
            &other_kind,
            &other_source,
            &coverage,
        ] {
            assert!(!ledger.is_acknowledged(distinct).unwrap());
        }
        assert!(ledger.acknowledge(&later_revision).unwrap());
        assert!(ledger.is_acknowledged(&original).unwrap());
        assert!(ledger.is_acknowledged(&later_revision).unwrap());
        assert!(!ledger.is_acknowledged(&coverage).unwrap());
    }

    #[test]
    fn revoke_restore_and_source_invalidation_are_exact() {
        let scratch = Scratch::new();
        let history = scratch.0.join("history.sqlite");
        drop(Store::open(&history).unwrap());
        let ledger = DecisionBookmarks::open(&history).unwrap();
        let codex = ExtensionId::parse("harness.codex").unwrap();
        let pi = ExtensionId::parse("harness.pi").unwrap();
        let codex_key = key(
            "harness.codex",
            "shared-session",
            None,
            "pending_request",
            "fact:event-1",
            1,
        );
        let codex_other = key(
            "harness.codex",
            "other-session",
            None,
            "pending_request",
            "fact:event-2",
            1,
        );
        let pi_key = key(
            "harness.pi",
            "shared-session",
            None,
            "pending_request",
            "fact:event-1",
            1,
        );

        assert!(!ledger.revoke(&codex_key).unwrap());
        assert!(ledger.acknowledge(&codex_key).unwrap());
        assert!(ledger.acknowledge(&codex_other).unwrap());
        assert!(ledger.acknowledge(&pi_key).unwrap());
        assert!(ledger.advance_last_seen(&codex, 9).unwrap());
        assert!(ledger.advance_last_seen(&pi, 4).unwrap());

        assert!(ledger.revoke(&codex_key).unwrap());
        assert!(!ledger.is_acknowledged(&codex_key).unwrap());
        assert!(!ledger.revoke(&codex_key).unwrap());
        assert!(ledger.acknowledge(&codex_key).unwrap());
        assert!(ledger.is_acknowledged(&codex_key).unwrap());
        drop(ledger);
        let ledger = DecisionBookmarks::open(&history).unwrap();
        assert!(ledger.is_acknowledged(&codex_key).unwrap());

        let invalidation = ledger.invalidate_source(&codex).unwrap();
        assert_eq!(invalidation.reviewed_removed, 2);
        assert!(invalidation.cursor_cleared);
        assert!(!ledger.is_acknowledged(&codex_key).unwrap());
        assert!(!ledger.is_acknowledged(&codex_other).unwrap());
        assert!(ledger.last_seen_cursor(&codex).unwrap().is_none());
        assert!(ledger.is_acknowledged(&pi_key).unwrap());
        assert_eq!(ledger.last_seen_cursor(&pi).unwrap().unwrap().cursor, 4);
        assert_eq!(
            ledger.invalidate_source(&codex).unwrap(),
            SourceInvalidation::default()
        );

        assert!(ledger.acknowledge(&codex_key).unwrap());
        assert!(ledger.advance_last_seen(&codex, 2).unwrap());
        assert_eq!(ledger.revoke_all().unwrap(), 2);
        assert!(!ledger.is_acknowledged(&codex_key).unwrap());
        assert!(!ledger.is_acknowledged(&pi_key).unwrap());
        assert_eq!(ledger.last_seen_cursor(&codex).unwrap().unwrap().cursor, 2);
        assert_eq!(ledger.revoke_all().unwrap(), 0);
    }

    #[test]
    fn older_v1_sidecars_read_and_migrate_additively() {
        let scratch = Scratch::new();
        let history = scratch.0.join("history.sqlite");
        drop(Store::open(&history).unwrap());
        let archive_before = fs::read(&history).unwrap();
        let state = sidecar(&scratch);
        let codex = ExtensionId::parse("harness.codex").unwrap();
        let fact = key(
            "harness.codex",
            "shared-session",
            Some("worker-1"),
            "agent_failed",
            "fact:event-9",
            3,
        );
        let binding = DecisionBookmarks::open(&history).unwrap().binding;
        assert!(create_private_state(&state).unwrap());
        {
            let connection = Connection::open(&state).unwrap();
            connection.execute_batch(V1_REVIEWED_SCHEMA).unwrap();
            connection
                .pragma_update(None, "application_id", APPLICATION_ID)
                .unwrap();
            connection.pragma_update(None, "user_version", 1).unwrap();
            connection
                .execute(
                    "INSERT INTO agenturm_decision_reviewed
                        (history_binding, source_id, session_id, worker_key, kind, anchor,
                         revision, acknowledged_at_unix_ns)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 10)",
                    params![
                        binding,
                        fact.source_id.as_str(),
                        fact.session_id,
                        fact.worker_id.as_deref().unwrap_or(""),
                        fact.kind,
                        fact.anchor,
                        3i64,
                    ],
                )
                .unwrap();
        }
        let v1_bytes = fs::read(&state).unwrap();
        let ledger = DecisionBookmarks::open(&history).unwrap();
        assert!(ledger.is_acknowledged(&fact).unwrap());
        assert!(ledger.last_seen_cursor(&codex).unwrap().is_none());
        assert_eq!(fs::read(&state).unwrap(), v1_bytes);

        assert!(ledger.advance_last_seen(&codex, 3).unwrap());
        assert!(ledger.is_acknowledged(&fact).unwrap());
        assert_eq!(ledger.last_seen_cursor(&codex).unwrap().unwrap().cursor, 3);
        {
            let connection = Connection::open(&state).unwrap();
            let version: i64 = connection
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .unwrap();
            assert_eq!(version, SCHEMA_VERSION);
        }
        assert_eq!(fs::read(&history).unwrap(), archive_before);
    }

    #[test]
    fn bounds_prune_oldest_reviews_and_cursors() {
        let scratch = Scratch::new();
        let history = scratch.0.join("history.sqlite");
        drop(Store::open(&history).unwrap());
        let bounds = DecisionBookmarkBounds {
            max_reviewed_keys: 2,
            max_source_cursors: 2,
        };
        let ledger = DecisionBookmarks::open_with_bounds(&history, bounds).unwrap();
        let first = key(
            "harness.codex",
            "session-1",
            None,
            "pending_request",
            "fact:event-1",
            1,
        );
        let second = key(
            "harness.codex",
            "session-2",
            None,
            "pending_request",
            "fact:event-2",
            1,
        );
        let third = key(
            "harness.codex",
            "session-3",
            None,
            "pending_request",
            "fact:event-3",
            1,
        );
        assert!(ledger.acknowledge(&first).unwrap());
        assert!(ledger.acknowledge(&second).unwrap());
        assert!(ledger.acknowledge(&third).unwrap());
        assert_eq!(
            ledger
                .acknowledged(&[first.clone(), second.clone(), third.clone()])
                .unwrap(),
            BTreeSet::from([second.clone(), third.clone()])
        );
        assert!(ledger.acknowledge(&first).unwrap());
        assert_eq!(
            ledger
                .acknowledged(&[first.clone(), second.clone(), third.clone()])
                .unwrap(),
            BTreeSet::from([first.clone(), third.clone()])
        );

        let a = ExtensionId::parse("harness.alpha").unwrap();
        let b = ExtensionId::parse("harness.beta").unwrap();
        let c = ExtensionId::parse("harness.gamma").unwrap();
        assert!(ledger.advance_last_seen(&a, 1).unwrap());
        tick();
        assert!(ledger.advance_last_seen(&b, 2).unwrap());
        tick();
        assert!(ledger.advance_last_seen(&c, 3).unwrap());
        assert!(ledger.last_seen_cursor(&a).unwrap().is_none());
        assert_eq!(ledger.last_seen_cursor(&b).unwrap().unwrap().cursor, 2);
        assert_eq!(ledger.last_seen_cursor(&c).unwrap().unwrap().cursor, 3);
        tick();
        assert!(ledger.advance_last_seen(&a, 4).unwrap());
        assert_eq!(ledger.last_seen_cursor(&a).unwrap().unwrap().cursor, 4);
        assert!(ledger.last_seen_cursor(&b).unwrap().is_none());
        assert_eq!(ledger.last_seen_cursor(&c).unwrap().unwrap().cursor, 3);

        let smaller = DecisionBookmarks::open_with_bounds(
            &history,
            DecisionBookmarkBounds {
                max_reviewed_keys: 1,
                max_source_cursors: 1,
            },
        )
        .unwrap();
        assert_eq!(
            smaller
                .acknowledged(&[first.clone(), third.clone()])
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            smaller.prune().unwrap(),
            DecisionPruneReport {
                reviewed_removed: 1,
                cursors_removed: 1,
            }
        );
        assert_eq!(
            smaller
                .acknowledged(&[first.clone(), third.clone()])
                .unwrap(),
            BTreeSet::from([first])
        );
        assert!(!smaller.is_acknowledged(&third).unwrap());
        assert_eq!(smaller.last_seen_cursor(&a).unwrap().unwrap().cursor, 4);
        assert!(smaller.last_seen_cursor(&c).unwrap().is_none());
        assert!(
            DecisionBookmarks::open_with_bounds(
                &history,
                DecisionBookmarkBounds {
                    max_reviewed_keys: 0,
                    max_source_cursors: 1,
                },
            )
            .is_err()
        );
    }

    #[test]
    fn keys_are_opaque_bounded_and_invalid_input_creates_no_state() {
        let scratch = Scratch::new();
        let history = scratch.0.join("history.sqlite");
        drop(Store::open(&history).unwrap());
        let source = ExtensionId::parse("harness.codex").unwrap();
        assert!(
            DecisionBookmarkKey::new(
                source.clone(),
                "session",
                None,
                "kind",
                "raw prompt with spaces",
                1,
            )
            .is_err()
        );
        assert!(
            DecisionBookmarkKey::new(source.clone(), "session", None, "kind", "line\nbreak", 1,)
                .is_err()
        );
        assert!(
            DecisionBookmarkKey::new(
                source.clone(),
                "session",
                None,
                "kind",
                "x".repeat(MAX_ANCHOR_BYTES + 1),
                1,
            )
            .is_err()
        );
        assert!(
            DecisionBookmarkKey::new(
                source.clone(),
                "session",
                None,
                "k".repeat(MAX_KIND_BYTES + 1),
                "fact:event-1",
                1,
            )
            .is_err()
        );
        assert!(
            DecisionBookmarkKey::new(
                source.clone(),
                "session",
                Some(String::new()),
                "kind",
                "fact:event-1",
                1,
            )
            .is_err()
        );
        assert!(
            DecisionBookmarkKey::new(
                source.clone(),
                "session",
                None,
                "kind",
                "fact:event-1",
                u64::MAX,
            )
            .is_err()
        );
        assert!(
            DecisionBookmarkKey::new(
                source,
                "session",
                None,
                "kind",
                "fact:event-1",
                i64::MAX as u64,
            )
            .is_ok()
        );

        let invalid = DecisionBookmarkKey {
            source_id: ExtensionId::parse("harness.codex").unwrap(),
            session_id: "session".into(),
            worker_id: None,
            kind: "kind".into(),
            anchor: "/home/private/transcript".into(),
            revision: 1,
        };
        let ledger = DecisionBookmarks::open(&history).unwrap();
        assert!(matches!(
            ledger.acknowledge(&invalid),
            Err(DecisionBookmarkError::Invalid(_))
        ));
        assert!(matches!(
            ledger.revoke(&invalid),
            Err(DecisionBookmarkError::Invalid(_))
        ));
        assert!(matches!(
            ledger.is_acknowledged(&invalid),
            Err(DecisionBookmarkError::Invalid(_))
        ));
        assert!(!sidecar(&scratch).exists());
    }

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "agenturm-decision-bookmarks-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}
