-- Storage V2 (C03) receipt, batch reference and SHA-256 digest schema fragment.
--
-- Digests are stored as exact 32-byte SQLite BLOBs. Receipts retain the
-- external request_id primary key; observations reference the exact unique
-- history batch sequence instead of repeating the request string.

CREATE TABLE agenturm_ingest_receipts (
    request_id TEXT PRIMARY KEY NOT NULL,
    source_id TEXT NOT NULL,
    batch_digest BLOB NOT NULL
        CHECK (typeof(batch_digest) = 'blob' AND length(batch_digest) = 32),
    event_count INTEGER NOT NULL CHECK (event_count >= 0)
);

CREATE TABLE agenturm_history_batches (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    request_id TEXT NOT NULL UNIQUE,
    admitted_at_unix_ns INTEGER NOT NULL DEFAULT 0
        CHECK (admitted_at_unix_ns >= 0),
    FOREIGN KEY (request_id) REFERENCES agenturm_ingest_receipts(request_id)
);

CREATE TABLE agenturm_observations (
    source_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    history_sequence INTEGER NOT NULL
        CHECK (typeof(history_sequence) = 'integer' AND history_sequence > 0),
    event_digest BLOB NOT NULL
        CHECK (typeof(event_digest) = 'blob' AND length(event_digest) = 32),
    scope TEXT NOT NULL CHECK (scope IN ('source', 'session')),
    session_id TEXT,
    worker_id TEXT,
    turn_id TEXT,
    operation_id TEXT,
    observed_at_unix_ns INTEGER NOT NULL
        CHECK (observed_at_unix_ns >= 0),
    kind_json TEXT NOT NULL,
    CHECK ((scope = 'source' AND session_id IS NULL AND worker_id IS NULL
            AND turn_id IS NULL AND operation_id IS NULL)
        OR (scope = 'session' AND session_id IS NOT NULL)),
    PRIMARY KEY (source_id, event_id, revision),
    FOREIGN KEY (history_sequence) REFERENCES agenturm_history_batches(sequence)
        DEFERRABLE INITIALLY DEFERRED
);

CREATE INDEX agenturm_observations_by_session
    ON agenturm_observations (session_id, observed_at_unix_ns, event_id, revision);

CREATE TABLE agenturm_retired_observations (
    source_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    event_digest BLOB NOT NULL
        CHECK (typeof(event_digest) = 'blob' AND length(event_digest) = 32),
    PRIMARY KEY (source_id, event_id, revision)
);
