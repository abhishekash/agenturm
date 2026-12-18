//! Explicit, synthetic-only entrypoint for qualifying the compact Storage V2
//! candidate (C10).
//!
//! This fixture composes the real C05 admission schema, C06 indexes, C09
//! auxiliary projections, and C02 history identity with the C07 history, C08
//! roster, and C09 usage readers. It is not a `Store`, cannot be opened from a
//! caller-provided path, and has no route to production `Store` dispatch.
//! Construction uses a fresh in-memory SQLite database and returns the handle
//! only after every schema/version contract validates. A failed initialization
//! drops the private connection; no partial candidate is published.
//!
//! The candidate deliberately leaves SQLite `user_version` at zero and stores
//! its own format/version marker in the synthetic database. It does not label
//! the C01 schema-36 wide clone as compact, change schema-35 behavior, activate
//! V2, or fall back to V1 to claim parity.
//!
//! This module is intentionally not registered by this change. The
//! orchestrator owns shared `lib.rs` dispatch and migration wiring; C10
//! qualification can register this module explicitly without changing the
//! production Store path.

#![allow(dead_code)]

use crate::v2_admission;
use crate::v2_history;
use crate::v2_indexes;
use crate::v2_projections;
use crate::v2_receipts::AdmissionOutcome;
use crate::v2_roster;
use crate::{ObservationBatch, SessionPage, SessionQuery};
use agenturm_kernel::retained_history::{UsageHistoryPage, UsageHistoryQuery};
use agenturm_kernel::{ExtensionId, ObservationPage, ObservationQuery};
use rusqlite::{Connection, OptionalExtension, params};
use std::fmt::{self, Display, Formatter};

/// This version is separate from the production SQLite `user_version`.
pub(crate) const SYNTHETIC_CANDIDATE_SCHEMA_VERSION: i64 = 1;

const FORMAT_KEY: &str = "storage_candidate_format";
const FORMAT_VALUE: &str = "agenturm.storage-v2.synthetic-compact";
const VERSION_KEY: &str = "storage_candidate_schema_version";
const VERSION_VALUE: &str = "1";
const AUXILIARY_TABLES: &[&str] = &[
    "agenturm_content_grants",
    "agenturm_eval_outcomes",
    "agenturm_eval_details",
    "agenturm_eval_detail_admissions",
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InitializationStage {
    C05Schema,
    C06Indexes,
    C09AuxiliarySchema,
    CandidateIdentity,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum CandidateError {
    Initialization { stage: &'static str, detail: String },
    InjectedInitializationFailure(&'static str),
    SchemaMismatch(&'static str),
    Admission(String),
    Read(String),
}

impl Display for CandidateError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Initialization { stage, detail } => {
                write!(
                    formatter,
                    "candidate initialization failed at {stage}: {detail}"
                )
            }
            Self::InjectedInitializationFailure(stage) => {
                write!(
                    formatter,
                    "injected candidate initialization failure after {stage}"
                )
            }
            Self::SchemaMismatch(detail) => {
                write!(
                    formatter,
                    "synthetic compact candidate schema mismatch: {detail}"
                )
            }
            Self::Admission(detail) => write!(formatter, "compact admission failed: {detail}"),
            Self::Read(detail) => write!(formatter, "compact candidate read failed: {detail}"),
        }
    }
}

impl std::error::Error for CandidateError {}

/// An owned compact fixture that can only be created as a new in-memory
/// synthetic database. The connection is intentionally private so callers
/// cannot substitute an operator database or bypass the fixture's schema.
pub(crate) struct SyntheticCandidateFixture {
    connection: Connection,
}

impl SyntheticCandidateFixture {
    /// Builds the composed compact schema in a new private in-memory database.
    pub(crate) fn create() -> std::result::Result<Self, CandidateError> {
        Self::create_inner(None)
    }

    fn create_inner(
        fail_after: Option<InitializationStage>,
    ) -> std::result::Result<Self, CandidateError> {
        let connection = Connection::open_in_memory()
            .map_err(|error| initialization_error("open synthetic database", error))?;

        connection
            .pragma_update(None, "foreign_keys", "ON")
            .map_err(|error| initialization_error("configure synthetic database", error))?;
        // Zero is intentional. The C10 candidate marker below is independent
        // of production schema versions 35 and 36.
        connection
            .pragma_update(None, "user_version", 0)
            .map_err(|error| initialization_error("configure synthetic version", error))?;
        connection
            .pragma_update(None, "application_id", 0)
            .map_err(|error| initialization_error("configure synthetic identity", error))?;

        v2_admission::create_schema(&connection)
            .map_err(|error| initialization_error("C05 schema", error))?;
        fail_after_if_requested(fail_after, InitializationStage::C05Schema)?;

        v2_indexes::install_indexes(&connection)
            .map_err(|error| initialization_error("C06 indexes", error))?;
        fail_after_if_requested(fail_after, InitializationStage::C06Indexes)?;

        v2_projections::install_projection_schema(&connection)
            .map_err(|error| initialization_error("C09 auxiliary schema", error))?;
        crate::initialize_history_identity(&connection)
            .map_err(|error| initialization_error("history identity", error))?;
        fail_after_if_requested(fail_after, InitializationStage::C09AuxiliarySchema)?;

        let transaction = connection
            .unchecked_transaction()
            .map_err(|error| initialization_error("candidate marker transaction", error))?;
        transaction
            .execute(
                "INSERT INTO agenturm_store_meta(key, value) VALUES (?1, ?2)",
                params![FORMAT_KEY, FORMAT_VALUE],
            )
            .map_err(|error| initialization_error("candidate format marker", error))?;
        transaction
            .execute(
                "INSERT INTO agenturm_store_meta(key, value) VALUES (?1, ?2)",
                params![VERSION_KEY, VERSION_VALUE],
            )
            .map_err(|error| initialization_error("candidate version marker", error))?;
        transaction
            .commit()
            .map_err(|error| initialization_error("candidate marker commit", error))?;
        fail_after_if_requested(fail_after, InitializationStage::CandidateIdentity)?;

        validate_candidate_shape(&connection)?;
        Ok(Self { connection })
    }

    /// Admits through the real C05 transaction boundary; no V1 mirror is used.
    pub(crate) fn admit_batch(
        &mut self,
        batch: &ObservationBatch,
    ) -> std::result::Result<AdmissionOutcome, CandidateError> {
        v2_admission::admit_compact_batch(&mut self.connection, batch)
            .map_err(|error| CandidateError::Admission(error.to_string()))
    }

    /// Reads the C07 compact observation page.
    pub(crate) fn query_observations(
        &self,
        query: &ObservationQuery,
    ) -> std::result::Result<ObservationPage, CandidateError> {
        v2_history::query_observations(&self.connection, query)
            .map_err(|error| CandidateError::Read(error.to_string()))
    }

    /// Reads the C08 compact current or snapshot-pinned session roster.
    pub(crate) fn query_sessions(
        &self,
        query: &SessionQuery,
    ) -> std::result::Result<SessionPage, CandidateError> {
        v2_roster::query_sessions(&self.connection, query)
            .map_err(|error| CandidateError::Read(error.to_string()))
    }

    /// Reads the C09 compact usage projection.
    pub(crate) fn query_usage_history(
        &self,
        query: &UsageHistoryQuery,
        allowed_sources: Option<&std::collections::BTreeSet<ExtensionId>>,
    ) -> std::result::Result<UsageHistoryPage, CandidateError> {
        v2_projections::query_usage_history(&self.connection, query, allowed_sources)
            .map_err(|error| CandidateError::Read(error.to_string()))
    }

    /// Returns the synthetic history identity bound into compact snapshots.
    pub(crate) fn history_identity(&self) -> std::result::Result<String, CandidateError> {
        crate::read_history_identity(&self.connection)
            .map_err(|_| CandidateError::SchemaMismatch("history identity is unavailable"))
    }

    fn validate_shape(&self) -> std::result::Result<(), CandidateError> {
        validate_candidate_shape(&self.connection)
    }

    #[cfg(test)]
    fn create_failing_after(
        stage: InitializationStage,
    ) -> std::result::Result<Self, CandidateError> {
        Self::create_inner(Some(stage))
    }
}

fn initialization_error(stage: &'static str, error: impl Display) -> CandidateError {
    CandidateError::Initialization {
        stage,
        detail: error.to_string(),
    }
}

fn fail_after_if_requested(
    requested: Option<InitializationStage>,
    completed: InitializationStage,
) -> std::result::Result<(), CandidateError> {
    if requested == Some(completed) {
        return Err(CandidateError::InjectedInitializationFailure(stage_name(
            completed,
        )));
    }
    Ok(())
}

const fn stage_name(stage: InitializationStage) -> &'static str {
    match stage {
        InitializationStage::C05Schema => "C05 schema",
        InitializationStage::C06Indexes => "C06 indexes",
        InitializationStage::C09AuxiliarySchema => "C09 auxiliary schema",
        InitializationStage::CandidateIdentity => "candidate identity",
    }
}

fn metadata_value(
    connection: &Connection,
    key: &str,
) -> std::result::Result<Option<String>, CandidateError> {
    connection
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key = ?1",
            [key],
            |row| row.get(0),
        )
        .optional()
        .map_err(|_| CandidateError::SchemaMismatch("candidate metadata is unreadable"))
}

fn schema_sql(
    connection: &Connection,
    name: &str,
) -> std::result::Result<Option<String>, CandidateError> {
    connection
        .query_row(
            "SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = ?1",
            [name],
            |row| row.get(0),
        )
        .optional()
        .map_err(|_| CandidateError::SchemaMismatch("auxiliary schema is unreadable"))
}

fn validate_auxiliary_schema(connection: &Connection) -> std::result::Result<(), CandidateError> {
    // Ask the authoritative C09 installer to construct a reference schema in
    // an isolated in-memory database, then compare the exact SQLite contracts.
    let expected = Connection::open_in_memory()
        .map_err(|_| CandidateError::SchemaMismatch("cannot build C09 schema reference"))?;
    expected
        .execute_batch(
            "CREATE TABLE agenturm_store_meta (
                key TEXT PRIMARY KEY NOT NULL,
                value TEXT NOT NULL
            )",
        )
        .map_err(|_| CandidateError::SchemaMismatch("cannot build C09 schema reference"))?;
    v2_projections::install_projection_schema(&expected)
        .map_err(|_| CandidateError::SchemaMismatch("cannot build C09 schema reference"))?;

    for table in AUXILIARY_TABLES {
        if schema_sql(connection, table)? != schema_sql(&expected, table)? {
            return Err(CandidateError::SchemaMismatch(
                "C09 auxiliary table definition is missing or drifted",
            ));
        }
    }
    Ok(())
}

/// Validates the independent C10 marker/version, compact C05 shape, C06 index
/// set, C09 auxiliary table contracts and history identity. A wide clone with
/// a production `user_version` cannot pass as this synthetic candidate.
fn validate_candidate_shape(connection: &Connection) -> std::result::Result<(), CandidateError> {
    let user_version = connection
        .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
        .map_err(|_| CandidateError::SchemaMismatch("SQLite user_version is unreadable"))?;
    if user_version != 0 {
        return Err(CandidateError::SchemaMismatch(
            "synthetic candidates must keep SQLite user_version at zero",
        ));
    }

    let application_id = connection
        .pragma_query_value(None, "application_id", |row| row.get::<_, i64>(0))
        .map_err(|_| CandidateError::SchemaMismatch("SQLite application_id is unreadable"))?;
    if application_id != 0 {
        return Err(CandidateError::SchemaMismatch(
            "synthetic candidates must not claim a production application ID",
        ));
    }

    if metadata_value(connection, FORMAT_KEY)?.as_deref() != Some(FORMAT_VALUE)
        || metadata_value(connection, VERSION_KEY)?.as_deref() != Some(VERSION_VALUE)
        || VERSION_VALUE.parse::<i64>().ok() != Some(SYNTHETIC_CANDIDATE_SCHEMA_VERSION)
    {
        return Err(CandidateError::SchemaMismatch(
            "synthetic candidate format or version marker is invalid",
        ));
    }

    v2_admission::validate_schema(connection)
        .map_err(|_| CandidateError::SchemaMismatch("C05 compact schema is invalid"))?;
    v2_indexes::validate_indexes(connection)
        .map_err(|_| CandidateError::SchemaMismatch("C06 compact indexes are invalid"))?;
    validate_auxiliary_schema(connection)?;
    crate::read_history_identity(connection)
        .map_err(|_| CandidateError::SchemaMismatch("history identity is unavailable"))?;
    Ok(())
}

#[cfg(test)]
#[path = "v2_c10_tests.rs"]
mod c10_tests;
