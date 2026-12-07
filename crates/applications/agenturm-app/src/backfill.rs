//! Writer-owned backfill status for cockpits attached to a local collector.

use agenturm_kernel::{BackfillProgress, BackfillState, ExtensionId, Kernel, Snapshot};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Deserialize, Serialize)]
struct Status {
    job: u64,
    updated: u64,
    progress: BackfillProgress,
}

fn unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn sibling(db: &Path, suffix: &str) -> PathBuf {
    let mut path = db.as_os_str().to_owned();
    path.push(suffix);
    path.into()
}

fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > 4096 {
        return None;
    }
    serde_json::from_reader(File::open(path).ok()?.take(4096)).ok()
}

fn write(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let staging = sibling(
        path,
        &format!(".{}-{}.tmp", std::process::id(), unix_millis()),
    );
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(&staging)?;
    let result = (|| {
        serde_json::to_writer(&mut file, value)?;
        file.flush()?;
        fs::rename(&staging, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(staging);
    }
    result
}

pub(super) fn cockpit_status(db: &Path, cancel: bool) -> BackfillProgress {
    let Some(status) = read::<Status>(&sibling(db, ".backfill-status")) else {
        return BackfillProgress::default();
    };
    let mut progress = status.progress;
    if matches!(
        progress.state,
        BackfillState::Running | BackfillState::Cancelling
    ) {
        if unix_millis().saturating_sub(status.updated) > 125_000 {
            progress.state = BackfillState::Paused;
            progress.phase = None;
        } else if (cancel && write(&sibling(db, ".backfill-cancel"), &status.job).is_ok())
            || read::<u64>(&sibling(db, ".backfill-cancel")) == Some(status.job)
        {
            progress.state = BackfillState::Cancelling;
        }
    }
    progress
}

pub(super) struct Jobs {
    path: PathBuf,
    job: u64,
    known: BTreeMap<ExtensionId, BackfillProgress>,
}

impl Jobs {
    pub(super) fn new(db: &Path) -> Self {
        Self {
            path: db.to_owned(),
            job: unix_millis(),
            known: BTreeMap::new(),
        }
    }

    pub(super) fn before_poll(&mut self, kernel: &mut Kernel) {
        if read::<u64>(&sibling(&self.path, ".backfill-cancel")) != Some(self.job) {
            return;
        }
        for (id, progress) in &mut self.known {
            if progress.state == BackfillState::Running {
                kernel.pause_source(id.clone());
                progress.state = BackfillState::Cancelled;
                progress.phase = None;
            }
        }
    }

    pub(super) fn after_poll(
        &mut self,
        selected: &[ExtensionId],
        snapshot: &Snapshot,
    ) -> Result<(), String> {
        self.known.retain(|source, _| selected.contains(source));
        for (source, progress) in &snapshot.backfill {
            // Keep the terminal result visible through ordinary idle polls.
            if progress.state == BackfillState::Cancelled
                && self
                    .known
                    .get(source)
                    .is_some_and(|job| job.state == BackfillState::Cancelled)
            {
                continue;
            }
            if progress.state == BackfillState::Idle
                && self
                    .known
                    .get(source)
                    .is_some_and(|job| job.state == BackfillState::Completed)
            {
                continue;
            }
            self.known.insert(source.clone(), *progress);
        }
        for failure in &snapshot.failures {
            if let Some(progress) = self.known.get_mut(&failure.extension_id) {
                progress.state = BackfillState::Failed;
                progress.phase = None;
            }
        }
        self.publish()
    }

    fn publish(&self) -> Result<(), String> {
        let priority = |state| match state {
            BackfillState::Running => 5,
            BackfillState::Failed => 4,
            BackfillState::Cancelled => 3,
            BackfillState::Paused => 2,
            BackfillState::Completed => 1,
            _ => 0,
        };
        let progress = self
            .known
            .values()
            .max_by_key(|progress| priority(progress.state))
            .copied()
            .unwrap_or_default();
        write(
            &sibling(&self.path, ".backfill-status"),
            &Status {
                job: self.job,
                updated: unix_millis(),
                progress,
            },
        )
        .map_err(|error| format!("publish backfill status failed: {error}"))
    }
}

impl Drop for Jobs {
    fn drop(&mut self) {
        let mut was_running = false;
        for progress in self.known.values_mut() {
            if progress.state == BackfillState::Running {
                progress.state = BackfillState::Paused;
                progress.phase = None;
                was_running = true;
            }
        }
        if was_running {
            let _ = self.publish();
        }
    }
}
