//! Orchestrator-owned logical integrity checks for explicit compact format v3.
//!
//! Ordinary replay lookups stay indexed and bounded. This separate, stable-read
//! scan validates source-wide replay-index locator/frame consistency, the
//! one-row-per-event latest-revision projection consumed by compact readers,
//! and stored D02 evidence frames against their row metadata.

use crate::evidence_blocks::{self, EvidenceBlockError};
use crate::replay_index::{self, ReplayIndexError};
use rusqlite::{Transaction, params};

const SOURCE_PAGE_SIZE: i64 = 64;

pub(crate) fn validate_replay_index_in(
    transaction: &Transaction<'_>,
) -> Result<(), ReplayIndexError> {
    let mut after_source: Option<String> = None;
    loop {
        let sources = {
            let mut statement = transaction.prepare(
                "SELECT source_id FROM agenturm_v3_replay_manifest
                   WHERE (?1 IS NULL OR source_id > ?1 COLLATE BINARY)
                 UNION
                 SELECT source_id FROM agenturm_v3_replay_blocks
                   WHERE (?1 IS NULL OR source_id > ?1 COLLATE BINARY)
                 UNION
                 SELECT source_id FROM agenturm_v3_replay_overflow
                   WHERE (?1 IS NULL OR source_id > ?1 COLLATE BINARY)
                 UNION
                 SELECT source_id FROM agenturm_retired_observations
                   WHERE (?1 IS NULL OR source_id > ?1 COLLATE BINARY)
                 ORDER BY source_id COLLATE BINARY
                 LIMIT ?2",
            )?;
            let rows = statement.query_map(params![after_source, SOURCE_PAGE_SIZE], |row| {
                row.get::<_, String>(0)
            })?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        if sources.is_empty() {
            return Ok(());
        }

        for source_id in &sources {
            replay_index::validate_source_integrity_in(transaction, source_id)?;
            validate_latest_retired_projection_in(transaction, source_id)?;
        }
        after_source = sources.last().cloned();
        if sources.len() < SOURCE_PAGE_SIZE as usize {
            return Ok(());
        }
    }
}

/// Decodes every stored D02 evidence frame and verifies its SQL-visible
/// metadata and owner/time-bound digest in bounded keyset pages.
pub(crate) fn validate_evidence_blocks_in(
    transaction: &Transaction<'_>,
) -> Result<(), EvidenceBlockError> {
    evidence_blocks::validate_all_blocks_in(transaction)
}

fn validate_latest_retired_projection_in(
    transaction: &Transaction<'_>,
    source_id: &str,
) -> Result<(), ReplayIndexError> {
    let expected_count = replay_index::unique_retired_event_count_in(transaction, source_id)?;
    let mut actual_count = 0i64;
    let mut previous_event: Option<String> = None;
    let mut statement = transaction.prepare(
        "SELECT event_id, revision, event_digest
           FROM agenturm_retired_observations
          WHERE source_id = ?1
          ORDER BY event_id COLLATE BINARY, revision",
    )?;
    let mut rows = statement.query([source_id])?;
    while let Some(row) = rows.next()? {
        let event_id: String = row.get(0)?;
        let revision = row.get::<_, i64>(1)?;
        let digest: Vec<u8> = row.get(2)?;
        let revision = u32::try_from(revision).map_err(|_| {
            ReplayIndexError::CorruptState("latest-retired projection revision is out of range")
        })?;
        let digest: [u8; 32] = digest.as_slice().try_into().map_err(|_| {
            ReplayIndexError::CorruptState(
                "latest-retired projection digest is not exactly 32 bytes",
            )
        })?;
        if previous_event
            .as_deref()
            .is_some_and(|previous| previous >= event_id.as_str())
            || replay_index::latest_retired_revision_in(transaction, source_id, &event_id)?
                != Some(revision)
            || replay_index::prior_event_digest_in(transaction, source_id, &event_id, revision)?
                != Some(digest)
        {
            return Err(ReplayIndexError::CorruptState(
                "latest-retired projection disagrees with replay index",
            ));
        }
        actual_count = actual_count
            .checked_add(1)
            .ok_or(ReplayIndexError::CorruptState(
                "latest-retired projection count overflowed",
            ))?;
        previous_event = Some(event_id);
    }
    if actual_count != expected_count {
        return Err(ReplayIndexError::CorruptState(
            "latest-retired projection count does not match replay events",
        ));
    }
    Ok(())
}
