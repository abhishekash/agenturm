//! Fresh-only V5 ordered locator index.
//!
//! The V4 locator table and indexes remain unchanged. V5 adds this partial
//! index so one `(source_key, session_id)` owner stream can seek and emit its
//! active locators in descending local timeline order without a temp sorter.

use rusqlite::{Connection, OptionalExtension};

pub(crate) const INDEX_NAME: &str = "agenturm_v5_active_locators_by_owner_time";
pub(crate) const INDEX_SQL: &str = "CREATE INDEX agenturm_v5_active_locators_by_owner_time
    ON agenturm_v4_observation_locators
       (source_key, session_id, observed_at_unix_ns DESC,
        event_id COLLATE BINARY DESC, revision DESC)
    WHERE state IN ('hot', 'archive')";

pub(crate) fn install_fresh_schema(connection: &Connection) -> rusqlite::Result<()> {
    connection.execute_batch(INDEX_SQL)
}

pub(crate) fn validate_schema(connection: &Connection) -> rusqlite::Result<()> {
    let object: Option<(String, String)> = connection
        .query_row(
            "SELECT type, sql FROM sqlite_schema WHERE name=?1",
            [INDEX_NAME],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if object
        .as_ref()
        .map(|(kind, sql)| (kind.as_str(), sql.as_str()))
        != Some(("index", INDEX_SQL))
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_v5_ordered_index_schema_validates() {
        let connection = Connection::open_in_memory().expect("open index fixture");
        connection
            .execute_batch(
                "CREATE TABLE agenturm_v4_observation_locators (
                     source_key INTEGER,
                     session_id TEXT,
                     observed_at_unix_ns INTEGER,
                     event_id TEXT COLLATE BINARY,
                     revision INTEGER,
                     state TEXT
                 );",
            )
            .expect("install locator fixture");
        install_fresh_schema(&connection).expect("install exact V5 index");
        validate_schema(&connection).expect("validate exact V5 index");

        connection
            .execute_batch(
                "DROP INDEX agenturm_v5_active_locators_by_owner_time;
                 CREATE INDEX agenturm_v5_active_locators_by_owner_time
                   ON agenturm_v4_observation_locators
                      (source_key, session_id, observed_at_unix_ns,
                       event_id, revision)
                   WHERE state IN ('hot', 'archive');",
            )
            .expect("replace with drifted index");
        assert!(validate_schema(&connection).is_err());
    }
}
