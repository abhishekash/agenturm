//! Explicit, synthetic-only entrypoint for qualifying the compact Storage V2
//! candidate (C10).
//!
//! This fixture composes the real C05 admission schema, C06 indexes, C09
//! auxiliary projections, and C02 history identity with the C07 history, C08
//! roster, and C09 usage readers. It is not a `Store` and has no route to
//! production `Store` dispatch. The normal composition fixture uses a fresh
//! in-memory SQLite database. The ignored disk qualifier reserves a new
//! synthetic file and returns a handle only after every schema/version
//! contract validates; later opens are explicit and validate the same exact
//! shape without initializing or migrating the file. A failed initialization
//! drops the private connection and cleans its owned database files while the
//! writer lease is retained.
//!
//! The candidate deliberately leaves SQLite `user_version` at zero and stores
//! its own format/version marker in the synthetic database. It does not label
//! the C01 schema-36 wide clone as compact, change schema-35 behavior, activate
//! V2, or fall back to V1 to claim parity.
//!
//! This module is registered only for store tests. It exercises the compact
//! components together without changing production dispatch or migration.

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
use std::fs::{self, OpenOptions};
use std::path::Path;

#[cfg(any(target_os = "linux", target_os = "macos"))]
use agenturm_storage_lease::WriterLease;

/// The compact target is schema 36, but this test-only candidate never claims
/// that production SQLite version. Its private metadata records both the
/// intended target and an independent synthetic-contract version.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CompactSchema36Contract {
    pub(crate) target_schema_version: i64,
    pub(crate) synthetic_contract_version: i64,
    pub(crate) format_marker: &'static str,
}

pub(crate) const COMPACT_SCHEMA36_CONTRACT: CompactSchema36Contract = CompactSchema36Contract {
    target_schema_version: 36,
    synthetic_contract_version: 1,
    format_marker: "agenturm.storage-v2.schema-36.synthetic-compact",
};

/// The deliberately narrow set of surfaces exercised by the synthetic
/// candidate. Listing these does not imply support for production migration,
/// retention, payload, telemetry, or `Store` dispatch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CandidateCapability {
    BatchAdmission,
    ObservationHistory,
    SessionRoster,
    UsageProjection,
}

pub(crate) const SUPPORTED_CANDIDATE_CAPABILITIES: &[CandidateCapability] = &[
    CandidateCapability::BatchAdmission,
    CandidateCapability::ObservationHistory,
    CandidateCapability::SessionRoster,
    CandidateCapability::UsageProjection,
];

const FORMAT_KEY: &str = "storage_candidate_format";
const VERSION_KEY: &str = "storage_candidate_schema_version";
const TARGET_VERSION_KEY: &str = "storage_candidate_target_schema_version";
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
    WriterLease(String),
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
            Self::WriterLease(detail) => {
                write!(formatter, "candidate writer lease failed: {detail}")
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

/// An owned compact fixture that can only be created in memory or as an
/// explicit fresh synthetic file. Disk candidates retain a writer lease for
/// the same lifetime as their single SQLite connection. Reopening is a
/// separate, validated operation; it never creates, migrates, or relabels a
/// database.
pub(crate) struct SyntheticCandidateFixture {
    connection: Connection,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    writer_lease: Option<WriterLease>,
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

        Self::initialize_connection(connection, fail_after, false, None)
    }

    /// Opens only a newly reserved file. The disk qualification runner passes a
    /// path inside its newly-created synthetic output directory; an existing
    /// file, symlink, database, or operator archive is refused by `create_new`.
    pub(crate) fn create_new_disk(path: &Path) -> std::result::Result<Self, CandidateError> {
        Self::create_new_disk_inner(path, None, None)
    }

    /// Creates a fresh candidate with a diagnostic page size before WAL or
    /// schema initialization. Only the C10 test runner uses this sensitivity
    /// hook.
    pub(crate) fn create_new_disk_with_page_size(
        path: &Path,
        page_size: u32,
    ) -> std::result::Result<Self, CandidateError> {
        Self::create_new_disk_inner(path, Some(page_size), None)
    }

    #[cfg(test)]
    fn create_new_disk_failing_after(
        path: &Path,
        stage: InitializationStage,
    ) -> std::result::Result<Self, CandidateError> {
        Self::create_new_disk_inner(path, None, Some(stage))
    }

    fn create_new_disk_inner(
        path: &Path,
        page_size: Option<u32>,
        fail_after: Option<InitializationStage>,
    ) -> std::result::Result<Self, CandidateError> {
        let path = absolute_database_path(path)?;
        reject_existing_database_sidecars(&path)?;
        reserve_new_candidate_file(&path)?;

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let mut writer_lease = match WriterLease::acquire(&path) {
            Ok(lease) => Some(lease),
            Err(error) => {
                return Err(CandidateError::WriterLease(error.to_string()));
            }
        };
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let writer_lease = ();

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let opened = open_new_candidate_connection(
            &path,
            writer_lease.as_ref().expect("new candidate lease"),
        );
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let opened = open_new_candidate_connection(&path);

        let initialized = opened.and_then(|connection| {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            writer_lease
                .as_ref()
                .expect("new candidate lease")
                .verify_admission()
                .map_err(|error| CandidateError::WriterLease(error.to_string()))?;
            Self::initialize_connection(connection, fail_after, true, page_size)
        });
        match initialized {
            Ok(mut candidate) => {
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                {
                    if let Err(error) = writer_lease
                        .as_ref()
                        .expect("new candidate lease")
                        .verify_admission()
                    {
                        drop(candidate);
                        let safe_to_remove = writer_lease
                            .as_ref()
                            .is_some_and(|lease| lease.verify_admission().is_ok());
                        if safe_to_remove {
                            remove_owned_database_files(&path);
                        }
                        drop(writer_lease);
                        return Err(CandidateError::WriterLease(error.to_string()));
                    }
                    candidate.writer_lease = writer_lease.take();
                }
                Ok(candidate)
            }
            Err(error) => {
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                let safe_to_remove = writer_lease
                    .as_ref()
                    .is_some_and(|lease| lease.verify_admission().is_ok());
                #[cfg(not(any(target_os = "linux", target_os = "macos")))]
                let safe_to_remove = true;

                if safe_to_remove {
                    remove_owned_database_files(&path);
                }
                drop(writer_lease);
                Err(error)
            }
        }
    }

    /// Opens an existing disk candidate only after read-only preflight and
    /// exact compact-shape validation. This operation never initializes or
    /// migrates an input database. The returned object owns one writable
    /// connection and, on supported Unix platforms, its writer lease.
    pub(crate) fn open_existing_disk(path: &Path) -> std::result::Result<Self, CandidateError> {
        let path = absolute_database_path(path)?;
        preflight_existing_candidate(&path)?;

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let writer_lease = WriterLease::acquire(&path)
            .map_err(|error| CandidateError::WriterLease(error.to_string()))?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        writer_lease
            .verify_admission()
            .map_err(|error| CandidateError::WriterLease(error.to_string()))?;

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let connection = open_leased_candidate_connection(&writer_lease)?;
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let connection = Connection::open_with_flags(
            &path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(|error| initialization_error("open existing compact candidate", error))?;

        {
            let transaction = connection.unchecked_transaction().map_err(|error| {
                initialization_error("validate reopened compact candidate", error)
            })?;
            validate_candidate_shape(&transaction)?;
            transaction.commit().map_err(|error| {
                initialization_error("finish compact candidate validation", error)
            })?;
        }
        configure_reopened_candidate_connection(&connection)?;

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        writer_lease
            .verify_admission()
            .map_err(|error| CandidateError::WriterLease(error.to_string()))?;

        Ok(Self {
            connection,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            writer_lease: Some(writer_lease),
        })
    }

    fn initialize_connection(
        connection: Connection,
        fail_after: Option<InitializationStage>,
        disk_backed: bool,
        page_size: Option<u32>,
    ) -> std::result::Result<Self, CandidateError> {
        if let Some(page_size) = page_size {
            connection
                .pragma_update(None, "page_size", i64::from(page_size))
                .map_err(|error| initialization_error("configure synthetic page size", error))?;
            let actual: i64 = connection
                .pragma_query_value(None, "page_size", |row| row.get(0))
                .map_err(|error| initialization_error("read synthetic page size", error))?;
            if actual != i64::from(page_size) {
                return Err(CandidateError::Initialization {
                    stage: "configure synthetic page size",
                    detail: format!("SQLite selected page size {actual}, expected {page_size}"),
                });
            }
        }
        if disk_backed {
            configure_retention_neutral_journal(&connection)?;
        }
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
                params![FORMAT_KEY, COMPACT_SCHEMA36_CONTRACT.format_marker],
            )
            .map_err(|error| initialization_error("candidate format marker", error))?;
        transaction
            .execute(
                "INSERT INTO agenturm_store_meta(key, value) VALUES (?1, ?2)",
                params![
                    VERSION_KEY,
                    COMPACT_SCHEMA36_CONTRACT
                        .synthetic_contract_version
                        .to_string()
                ],
            )
            .map_err(|error| initialization_error("candidate version marker", error))?;
        transaction
            .execute(
                "INSERT INTO agenturm_store_meta(key, value) VALUES (?1, ?2)",
                params![
                    TARGET_VERSION_KEY,
                    COMPACT_SCHEMA36_CONTRACT.target_schema_version.to_string()
                ],
            )
            .map_err(|error| initialization_error("candidate target schema marker", error))?;
        transaction
            .commit()
            .map_err(|error| initialization_error("candidate marker commit", error))?;
        fail_after_if_requested(fail_after, InitializationStage::CandidateIdentity)?;

        validate_candidate_shape(&connection)?;
        Ok(Self {
            connection,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            writer_lease: None,
        })
    }

    /// Admits through the real C05 transaction boundary; no V1 mirror is used.
    pub(crate) fn admit_batch(
        &mut self,
        batch: &ObservationBatch,
    ) -> std::result::Result<AdmissionOutcome, CandidateError> {
        self.verify_write_admission()?;
        v2_admission::admit_compact_batch(&mut self.connection, batch)
            .map_err(|error| CandidateError::Admission(error.to_string()))
    }

    /// Replaces the default session index with the C10-only hybrid diagnostic.
    ///
    /// This changes only the private synthetic fixture and deliberately makes
    /// its schema fail the normal C05/C06 candidate-shape validation.
    #[cfg(test)]
    pub(crate) fn configure_hybrid_session_index_for_test(
        &mut self,
    ) -> std::result::Result<(), CandidateError> {
        self.verify_write_admission()?;
        configure_hybrid_session_index_for_test(&self.connection)
    }

    #[cfg(test)]
    pub(crate) fn admit_batch_session_locality(
        &mut self,
        batch: &ObservationBatch,
    ) -> std::result::Result<AdmissionOutcome, CandidateError> {
        self.verify_write_admission()?;
        v2_admission::admit_compact_batch_session_locality(&mut self.connection, batch)
            .map_err(|error| CandidateError::Admission(error.to_string()))
    }

    /// Replaces the full C07 session ordering index with a diagnostic-only
    /// `(session_key, observed_at_unix_ns)` index. This deliberately does not
    /// pass candidate schema validation and is available only to tests.
    #[cfg(test)]
    pub(crate) fn configure_narrow_session_index_for_test(
        &mut self,
    ) -> std::result::Result<(), CandidateError> {
        self.verify_write_admission()?;
        self.connection
            .execute_batch(
                "DROP INDEX agenturm_observations_by_session;
                 CREATE INDEX agenturm_observations_by_session
                     ON agenturm_observations (session_key, observed_at_unix_ns);",
            )
            .map_err(|error| initialization_error("diagnostic narrow session index", error))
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

    fn verify_write_admission(&self) -> std::result::Result<(), CandidateError> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(lease) = &self.writer_lease {
            lease
                .verify_admission()
                .map_err(|error| CandidateError::WriterLease(error.to_string()))?;
        }
        Ok(())
    }

    /// Returns the same SQLite connection used by the typed admission and
    /// reader methods. Only C10's raw inventory/profiling diagnostics use it.
    pub(crate) fn diagnostic_connection(&self) -> &Connection {
        &self.connection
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

fn absolute_database_path(path: &Path) -> std::result::Result<std::path::PathBuf, CandidateError> {
    std::path::absolute(path)
        .map_err(|error| initialization_error("resolve compact candidate path", error))
}

fn reserve_new_candidate_file(path: &Path) -> std::result::Result<(), CandidateError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .map_err(|error| initialization_error("reserve new compact database", error))?;
    }
    #[cfg(not(unix))]
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| initialization_error("reserve new compact database", error))?;
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn open_new_candidate_connection(
    path: &Path,
    lease: &WriterLease,
) -> std::result::Result<Connection, CandidateError> {
    lease
        .verify_admission()
        .map_err(|error| CandidateError::WriterLease(error.to_string()))?;
    let connection = Connection::open_with_flags(
        lease.database_path(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|error| initialization_error("open new compact database", error))?;
    lease
        .verify_admission()
        .map_err(|error| CandidateError::WriterLease(error.to_string()))?;
    if std::fs::canonicalize(path).ok().as_deref() != Some(lease.database_path()) {
        return Err(CandidateError::WriterLease(
            "new compact database path changed while opening".to_owned(),
        ));
    }
    Ok(connection)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn open_new_candidate_connection(path: &Path) -> std::result::Result<Connection, CandidateError> {
    Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|error| initialization_error("open new compact database", error))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn open_leased_candidate_connection(
    lease: &WriterLease,
) -> std::result::Result<Connection, CandidateError> {
    lease
        .verify_admission()
        .map_err(|error| CandidateError::WriterLease(error.to_string()))?;
    let connection = Connection::open_with_flags(
        lease.database_path(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|error| initialization_error("open existing compact candidate", error))?;
    lease
        .verify_admission()
        .map_err(|error| CandidateError::WriterLease(error.to_string()))?;
    Ok(connection)
}

fn preflight_existing_candidate(path: &Path) -> std::result::Result<(), CandidateError> {
    let connection = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|error| initialization_error("preflight compact candidate", error))?;
    let transaction = connection
        .unchecked_transaction()
        .map_err(|error| initialization_error("preflight compact candidate", error))?;
    validate_candidate_shape(&transaction)?;
    transaction
        .commit()
        .map_err(|error| initialization_error("finish compact candidate preflight", error))
}

fn configure_reopened_candidate_connection(
    connection: &Connection,
) -> std::result::Result<(), CandidateError> {
    let journal_mode: String = connection
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .map_err(|error| initialization_error("read compact journal mode", error))?;
    if !journal_mode.eq_ignore_ascii_case("wal") {
        return Err(CandidateError::SchemaMismatch(
            "disk compact candidate must retain WAL journal mode",
        ));
    }
    for (name, value, stage) in [
        ("synchronous", "FULL", "configure full synchronization"),
        ("foreign_keys", "ON", "configure foreign keys"),
        ("secure_delete", "ON", "configure secure deletion"),
        ("wal_autocheckpoint", "0", "preserve WAL frames"),
    ] {
        connection
            .pragma_update(None, name, value)
            .map_err(|error| initialization_error(stage, error))?;
    }
    Ok(())
}

fn initialization_error(stage: &'static str, error: impl Display) -> CandidateError {
    CandidateError::Initialization {
        stage,
        detail: error.to_string(),
    }
}

/// Installs a test-only hybrid session index and transactionally classifies
/// already-admitted dense `(session, timestamp)` groups.
///
/// The narrow index remains available to other compact readers. Only C07's
/// test-only hybrid reader consults the sparse group directory and dense
/// ordered index. Production schema, validation, and admission do not use
/// these objects.
#[cfg(test)]
pub(crate) fn configure_hybrid_session_index_for_test(
    connection: &Connection,
) -> std::result::Result<(), CandidateError> {
    const PROMOTION_THRESHOLD: usize = 32;
    let threshold = i64::try_from(PROMOTION_THRESHOLD)
        .map_err(|error| initialization_error("hybrid promotion threshold", error))?;
    let transaction = connection
        .unchecked_transaction()
        .map_err(|error| initialization_error("hybrid index transaction", error))?;
    transaction
        .execute_batch(&format!(
            "ALTER TABLE agenturm_observations
                 ADD COLUMN c10_test_order_promoted INTEGER NOT NULL DEFAULT 0
                 CHECK (c10_test_order_promoted IN (0, 1));

             CREATE TABLE agenturm_c10_dense_session_groups (
                 session_key INTEGER NOT NULL,
                 observed_at_unix_ns INTEGER NOT NULL,
                 row_count INTEGER NOT NULL CHECK (row_count >= {threshold}),
                 min_history_sequence INTEGER NOT NULL CHECK (min_history_sequence > 0),
                 PRIMARY KEY (session_key, observed_at_unix_ns)
             ) WITHOUT ROWID;

             INSERT INTO agenturm_c10_dense_session_groups
                 (session_key, observed_at_unix_ns, row_count, min_history_sequence)
             SELECT session_key, observed_at_unix_ns, COUNT(*), MIN(history_sequence)
             FROM agenturm_observations
             WHERE session_key IS NOT NULL
             GROUP BY session_key, observed_at_unix_ns
             HAVING COUNT(*) >= {threshold};

             UPDATE agenturm_observations
             SET c10_test_order_promoted = 1
             WHERE session_key IS NOT NULL
               AND EXISTS (
                   SELECT 1 FROM agenturm_c10_dense_session_groups AS dense
                   WHERE dense.session_key = agenturm_observations.session_key
                     AND dense.observed_at_unix_ns =
                         agenturm_observations.observed_at_unix_ns
               );

             DROP INDEX agenturm_observations_by_session;
             CREATE INDEX agenturm_observations_by_session
                 ON agenturm_observations (session_key, observed_at_unix_ns);
             CREATE INDEX agenturm_observations_by_dense_session
                 ON agenturm_observations
                    (session_key, observed_at_unix_ns, event_id, revision)
                 WHERE c10_test_order_promoted = 1;

             CREATE TRIGGER agenturm_c10_test_promote_dense_session_groups
             AFTER INSERT ON agenturm_observations
             WHEN NEW.session_key IS NOT NULL
             BEGIN
                 UPDATE agenturm_c10_dense_session_groups
                 SET row_count = row_count + 1
                 WHERE session_key = NEW.session_key
                   AND observed_at_unix_ns = NEW.observed_at_unix_ns;

                 INSERT OR IGNORE INTO agenturm_c10_dense_session_groups
                     (session_key, observed_at_unix_ns, row_count,
                      min_history_sequence)
                 SELECT NEW.session_key, NEW.observed_at_unix_ns, COUNT(*),
                        MIN(history_sequence)
                 FROM agenturm_observations
                 WHERE session_key = NEW.session_key
                   AND observed_at_unix_ns = NEW.observed_at_unix_ns
                   AND NOT EXISTS (
                       SELECT 1
                       FROM agenturm_c10_dense_session_groups AS dense
                       WHERE dense.session_key = NEW.session_key
                         AND dense.observed_at_unix_ns = NEW.observed_at_unix_ns
                   )
                 HAVING COUNT(*) >= {threshold};

                 UPDATE agenturm_observations
                 SET c10_test_order_promoted = 1
                 WHERE session_key = NEW.session_key
                   AND observed_at_unix_ns = NEW.observed_at_unix_ns
                   AND c10_test_order_promoted = 0
                   AND EXISTS (
                       SELECT 1 FROM agenturm_c10_dense_session_groups AS dense
                       WHERE dense.session_key = NEW.session_key
                         AND dense.observed_at_unix_ns = NEW.observed_at_unix_ns
                   );
             END;"
        ))
        .map_err(|error| initialization_error("hybrid session index", error))?;
    transaction
        .commit()
        .map_err(|error| initialization_error("hybrid index commit", error))
}

/// Matches the writable V1 Store's WAL durability settings and disables
/// automatic checkpoints on both connections so the actual WAL remains
/// available for the sealed profiler snapshot.
pub(crate) fn configure_retention_neutral_journal(
    connection: &Connection,
) -> std::result::Result<(), CandidateError> {
    connection
        .pragma_update(None, "journal_mode", "WAL")
        .map_err(|error| initialization_error("configure WAL journal", error))?;
    let journal_mode: String = connection
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .map_err(|error| initialization_error("read WAL journal mode", error))?;
    if !journal_mode.eq_ignore_ascii_case("wal") {
        return Err(CandidateError::Initialization {
            stage: "configure WAL journal",
            detail: format!("SQLite selected journal mode {journal_mode:?}, expected WAL"),
        });
    }
    for (name, value, stage) in [
        ("synchronous", "FULL", "configure full synchronization"),
        ("foreign_keys", "ON", "configure foreign keys"),
        ("secure_delete", "ON", "configure secure deletion"),
        ("wal_autocheckpoint", "0", "preserve WAL frames"),
    ] {
        connection
            .pragma_update(None, name, value)
            .map_err(|error| initialization_error(stage, error))?;
    }
    Ok(())
}

fn remove_owned_database_files(path: &Path) {
    let mut owned = vec![path.to_owned()];
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar = path.as_os_str().to_owned();
        sidecar.push(suffix);
        owned.push(sidecar.into());
    }
    for file in owned {
        let _ = fs::remove_file(file);
    }
}

fn reject_existing_database_sidecars(path: &Path) -> std::result::Result<(), CandidateError> {
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar = path.as_os_str().to_owned();
        sidecar.push(suffix);
        let sidecar: std::path::PathBuf = sidecar.into();
        match fs::symlink_metadata(&sidecar) {
            Ok(_) => {
                return Err(CandidateError::Initialization {
                    stage: "reserve new compact database",
                    detail: format!("refusing existing SQLite sidecar {}", sidecar.display()),
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(initialization_error(
                    "inspect compact database sidecar",
                    error,
                ));
            }
        }
    }
    Ok(())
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

type SchemaObjectInventory = std::collections::BTreeMap<(String, String), String>;

fn schema_object_inventory(
    connection: &Connection,
) -> std::result::Result<SchemaObjectInventory, CandidateError> {
    let mut statement = connection
        .prepare(
            "SELECT type, name, sql FROM sqlite_schema
             WHERE name NOT LIKE 'sqlite_%'
             ORDER BY type, name",
        )
        .map_err(|_| CandidateError::SchemaMismatch("schema object inventory is unreadable"))?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?.unwrap_or_default(),
            ))
        })
        .map_err(|_| CandidateError::SchemaMismatch("schema object inventory is unreadable"))?;
    rows.map(|row| {
        let (kind, name, sql) = row
            .map_err(|_| CandidateError::SchemaMismatch("schema object inventory is unreadable"))?;
        Ok(((kind, name), sql))
    })
    .collect()
}

fn expected_schema_object_inventory() -> std::result::Result<SchemaObjectInventory, CandidateError>
{
    let expected = Connection::open_in_memory()
        .map_err(|_| CandidateError::SchemaMismatch("cannot build compact schema reference"))?;
    expected
        .pragma_update(None, "foreign_keys", "ON")
        .map_err(|_| CandidateError::SchemaMismatch("cannot build compact schema reference"))?;
    v2_admission::create_schema(&expected)
        .map_err(|_| CandidateError::SchemaMismatch("cannot build compact schema reference"))?;
    v2_indexes::install_indexes(&expected)
        .map_err(|_| CandidateError::SchemaMismatch("cannot build compact schema reference"))?;
    v2_projections::install_projection_schema(&expected)
        .map_err(|_| CandidateError::SchemaMismatch("cannot build compact schema reference"))?;
    schema_object_inventory(&expected)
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

/// Validates the explicit schema-36 compact target marker, independent
/// synthetic contract version, complete C02/C03/C05/C06/C09 object inventory,
/// initialization constraints and history identity. This accepts only the
/// fresh synthetic candidate; it does not open or relabel a schema-35 source or
/// C01's schema-36 wide clone.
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

    if metadata_value(connection, FORMAT_KEY)?.as_deref()
        != Some(COMPACT_SCHEMA36_CONTRACT.format_marker)
        || metadata_value(connection, VERSION_KEY)?.and_then(|value| value.parse::<i64>().ok())
            != Some(COMPACT_SCHEMA36_CONTRACT.synthetic_contract_version)
        || metadata_value(connection, TARGET_VERSION_KEY)?
            .and_then(|value| value.parse::<i64>().ok())
            != Some(COMPACT_SCHEMA36_CONTRACT.target_schema_version)
    {
        return Err(CandidateError::SchemaMismatch(
            "synthetic compact schema-36 contract marker is invalid",
        ));
    }

    v2_admission::validate_schema(connection)
        .map_err(|_| CandidateError::SchemaMismatch("C05 compact schema is invalid"))?;
    v2_indexes::validate_indexes(connection)
        .map_err(|_| CandidateError::SchemaMismatch("C06 compact indexes are invalid"))?;
    validate_auxiliary_schema(connection)?;
    if schema_object_inventory(connection)? != expected_schema_object_inventory()? {
        return Err(CandidateError::SchemaMismatch(
            "compact schema object inventory is missing, unexpected, or drifted",
        ));
    }
    crate::read_history_identity(connection)
        .map_err(|_| CandidateError::SchemaMismatch("history identity is unavailable"))?;
    Ok(())
}

#[cfg(test)]
#[path = "v2_c10_tests.rs"]
mod c10_tests;

#[cfg(test)]
#[path = "v2_c10_disk.rs"]
mod c10_disk;
