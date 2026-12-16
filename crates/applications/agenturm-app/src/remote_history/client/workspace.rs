//! Private per-receiver workspace marker for local workflow state.
//!
//! This mirrors the broker workspace marker policy without requiring the
//! Linux broker module to compile on macOS.

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub(super) fn private_workspace_marker(
    directory: &Path,
    expected: &str,
) -> Result<PathBuf, String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};

    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .map_err(|error| format!("Create history workspace: {error}"))?;
    let metadata = std::fs::symlink_metadata(directory).map_err(|error| error.to_string())?;
    // SAFETY: geteuid has no arguments or preconditions.
    let uid = unsafe { libc::geteuid() };
    if !metadata.is_dir() || metadata.uid() != uid || metadata.mode() & 0o077 != 0 {
        return Err("History workspace directory must be private and owned by the client".into());
    }
    let marker = directory.join("identity");
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| error.to_string())?
        .as_nanos();
    let temporary = directory.join(format!(".identity-{}-{nonce}", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&temporary)
        .map_err(|error| error.to_string())?;
    let publication = (|| -> Result<(), String> {
        file.write_all(expected.as_bytes())
            .map_err(|error| error.to_string())?;
        file.sync_all().map_err(|error| error.to_string())?;
        match rustix::fs::renameat_with(
            rustix::fs::CWD,
            &temporary,
            rustix::fs::CWD,
            &marker,
            rustix::fs::RenameFlags::NOREPLACE,
        ) {
            Ok(()) => Ok(()),
            Err(rustix::io::Errno::EXIST) => Ok(()),
            Err(error) => Err(error.to_string()),
        }
    })();
    drop(file);
    let cleanup = std::fs::remove_file(&temporary);
    publication?;
    match cleanup {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.to_string()),
    }
    File::open(directory)
        .and_then(|file| file.sync_all())
        .map_err(|error| error.to_string())?;
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&marker)
        .map_err(|error| error.to_string())?;
    let metadata = file.metadata().map_err(|error| error.to_string())?;
    if !metadata.is_file()
        || metadata.uid() != uid
        || metadata.nlink() != 1
        || metadata.mode() & 0o077 != 0
    {
        return Err("Invalid history workspace identity file".into());
    }
    let mut contents = String::new();
    (&mut file)
        .take(256)
        .read_to_string(&mut contents)
        .map_err(|error| error.to_string())?;
    if contents != expected {
        return Err("History workspace identity changed".into());
    }
    Ok(marker)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::MetadataExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn workspace_marker_is_private_stable_and_identity_bound() {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "agenturm-remote-workspace-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let directory = root.join("receivers").join("a".repeat(64));
        let expected = format!("agenturm-http-history/1\n{}\n", "b".repeat(64));
        let marker = private_workspace_marker(&directory, &expected).unwrap();
        assert_eq!(marker, directory.join("identity"));
        assert_eq!(fs::read_to_string(&marker).unwrap(), expected);
        assert_eq!(fs::metadata(&directory).unwrap().mode() & 0o7777, 0o700);
        assert_eq!(fs::metadata(&marker).unwrap().mode() & 0o7777, 0o600);
        assert_eq!(
            private_workspace_marker(&directory, &expected).unwrap(),
            marker
        );
        assert!(
            private_workspace_marker(&directory, &format!("{expected}changed"))
                .unwrap_err()
                .contains("identity changed")
        );
        fs::remove_dir_all(&root).unwrap();
    }
}
