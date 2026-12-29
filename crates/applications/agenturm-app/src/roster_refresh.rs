//! Keep auto-refresh inexpensive when roster inputs have not changed.

use agenturm_store::Store;
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

const METADATA_REFRESH_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DatabaseStamp {
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
    #[cfg(unix)]
    created: Option<SystemTime>,
    #[cfg(unix)]
    changed: (i64, i64),
    length: u64,
    modified: Option<SystemTime>,
}

pub(super) fn database_stamp(path: &Path) -> Option<DatabaseStamp> {
    DatabaseStamp::read(path)
}

impl DatabaseStamp {
    /// An in-process roster proof. The file's path and metadata stay out of
    /// the commands and screens that carry the opaque binding.
    ///
    /// Non-Unix platforms return `None`: legacy selections without a persisted
    /// history identity cannot verify their file, so they fail closed and
    /// require a persisted history identity or incarnation.
    pub(super) fn history_file_binding(self) -> Option<agenturm_ui::LocalHistoryFile> {
        #[cfg(unix)]
        {
            use sha2::{Digest, Sha256};
            let mut digest = Sha256::new();
            digest.update(b"agenturm-cockpit-history-file/1");
            digest.update(self.device.to_be_bytes());
            digest.update(self.inode.to_be_bytes());
            if let Some(created) = self
                .created
                .and_then(|created| created.duration_since(SystemTime::UNIX_EPOCH).ok())
            {
                digest.update(created.as_nanos().to_be_bytes());
            }
            let identity = digest.finalize().into();
            let mut version = Sha256::new();
            version.update(b"agenturm-cockpit-history-file-version/1");
            version.update(self.length.to_be_bytes());
            version.update(self.changed.0.to_be_bytes());
            version.update(self.changed.1.to_be_bytes());
            Some(agenturm_ui::LocalHistoryFile {
                identity,
                version: version.finalize().into(),
            })
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    fn read(path: &Path) -> Option<Self> {
        let metadata = fs::metadata(path).ok()?;
        if !metadata.is_file() {
            return None;
        }
        Some(Self {
            #[cfg(unix)]
            device: {
                use std::os::unix::fs::MetadataExt;
                metadata.dev()
            },
            #[cfg(unix)]
            inode: {
                use std::os::unix::fs::MetadataExt;
                metadata.ino()
            },
            #[cfg(unix)]
            created: metadata.created().ok(),
            #[cfg(unix)]
            changed: {
                use std::os::unix::fs::MetadataExt;
                (metadata.ctime(), metadata.ctime_nsec())
            },
            length: metadata.len(),
            modified: metadata.modified().ok(),
        })
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct Revision {
    history: i64,
    history_identity: Option<String>,
    incarnation: Option<agenturm_kernel::ReadIncarnation>,
    database: Option<DatabaseStamp>,
    source_config: Option<DatabaseStamp>,
    sidecars: [Option<(SystemTime, u64)>; 4],
    local_day: std::ops::Range<u64>,
    notice: Option<String>,
}

impl Revision {
    pub(super) fn read(store: &Store, db: &Path, notice: Option<String>) -> Option<Self> {
        let history = store.data_version().ok()?;
        let history_identity = store.history_identity().ok();
        let incarnation = store.read_incarnation().ok().flatten();
        let database = DatabaseStamp::read(db);
        let source_config = std::env::var_os("AGENTURM_CONTENT_CONFIG")
            .map(PathBuf::from)
            .unwrap_or_else(|| db.with_file_name("sources.json"));
        let source_config = DatabaseStamp::read(&source_config);
        // SQLite's change counter is scoped to the history DB. The roster
        // also reflects edits and acknowledgments written to separate stores.
        let suffixes = [
            ".workspace.sqlite",
            ".workspace.sqlite-wal",
            ".reviews.sqlite",
            ".reviews.sqlite-wal",
        ];
        let mut sidecars = [None; 4];
        for (stamp, suffix) in sidecars.iter_mut().zip(suffixes) {
            let mut path = db.as_os_str().to_owned();
            path.push(suffix);
            *stamp = match fs::metadata(path) {
                Ok(stat) => Some((stat.modified().ok()?, stat.len())),
                Err(error) if error.kind() == ErrorKind::NotFound => None,
                Err(_) => return None,
            };
        }
        Some(Self {
            history,
            history_identity,
            incarnation,
            database,
            source_config,
            sidecars,
            local_day: super::local_day::current(),
            notice,
        })
    }
}

pub(super) fn unchanged(last: &Option<(Revision, Instant)>, now: Option<&Revision>) -> bool {
    last.as_ref().is_some_and(|(revision, read_at)| {
        now == Some(revision) && read_at.elapsed() < METADATA_REFRESH_INTERVAL
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probes_detect_sidecar_changes_database_replacement_and_aged_metadata() {
        let scratch = std::env::temp_dir().join(format!(
            "agenturm-roster-revision-{}-{:?}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&scratch).unwrap();
        let db = scratch.join("history.sqlite");
        let writer = Store::open(&db).unwrap();
        let reader = Store::open_read_only(&db).unwrap();
        let read = |notice| Revision::read(&reader, &db, notice);
        let last = read(None).map(|revision| (revision, Instant::now()));
        assert!(unchanged(&last, read(None).as_ref()));
        assert!(!unchanged(
            &last,
            read(Some("collector ready".into())).as_ref()
        ));

        let stale =
            read(None).map(|revision| (revision, Instant::now() - METADATA_REFRESH_INTERVAL));
        assert!(!unchanged(&stale, read(None).as_ref()));
        fs::write(scratch.join("history.sqlite.reviews.sqlite"), "updated").unwrap();
        assert!(!unchanged(&last, read(None).as_ref()));
        if std::env::var_os("AGENTURM_CONTENT_CONFIG").is_none() {
            fs::write(scratch.join("sources.json"), "{}\n").unwrap();
            assert!(
                !unchanged(&last, read(None).as_ref()),
                "configured source scope changes must invalidate cached enrichment"
            );
        }

        let replacement = scratch.join("replacement.sqlite");
        fs::copy(&db, &replacement).unwrap();
        fs::rename(&replacement, &db).unwrap();
        assert!(
            !unchanged(&last, read(None).as_ref()),
            "replaced history file must invalidate the cached roster"
        );
        drop(reader);
        drop(writer);
        fs::remove_dir_all(scratch).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn history_file_binding_separates_in_place_writes_from_file_identity() {
        use std::os::unix::fs::MetadataExt;

        let scratch = std::env::temp_dir().join(format!(
            "agenturm-history-binding-{}-{:?}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&scratch).unwrap();
        let path = scratch.join("history.sqlite");
        fs::write(&path, b"original").unwrap();
        let before_inode = fs::metadata(&path).unwrap().ino();
        let before = database_stamp(&path)
            .and_then(DatabaseStamp::history_file_binding)
            .unwrap();
        fs::write(&path, b"overwritten in place").unwrap();
        assert_eq!(fs::metadata(&path).unwrap().ino(), before_inode);
        let after = database_stamp(&path)
            .and_then(DatabaseStamp::history_file_binding)
            .unwrap();
        assert_eq!(after.identity, before.identity);
        assert_ne!(after.version, before.version);

        let replacement = scratch.join("replacement.sqlite");
        fs::write(&replacement, b"replacement").unwrap();
        fs::rename(&replacement, &path).unwrap();
        let replaced = database_stamp(&path)
            .and_then(DatabaseStamp::history_file_binding)
            .unwrap();
        assert_ne!(replaced.identity, before.identity);
        fs::remove_dir_all(scratch).unwrap();
    }
}
