//! Keep auto-refresh inexpensive when roster inputs have not changed.

use agenturm_store::Store;
use std::{
    fs,
    io::ErrorKind,
    path::Path,
    time::{Duration, Instant, SystemTime},
};

const METADATA_REFRESH_INTERVAL: Duration = Duration::from_secs(30);

#[derive(PartialEq, Eq)]
pub(super) struct Revision {
    history: i64,
    sidecars: [Option<(SystemTime, u64)>; 4],
    local_day: std::ops::Range<u64>,
    notice: Option<String>,
}

impl Revision {
    pub(super) fn read(store: &Store, db: &Path, notice: Option<String>) -> Option<Self> {
        let history = store.data_version().ok()?;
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
    fn probes_detect_sidecar_changes_and_aged_metadata() {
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
        drop(reader);
        drop(writer);
        fs::remove_dir_all(scratch).unwrap();
    }
}
