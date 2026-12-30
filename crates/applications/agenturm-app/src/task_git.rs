//! Capture bounded local Git workspace metadata for an explicitly selected task.

use agenturm_protocol::observation::{
    ArtifactRevisionObservation, ArtifactRevisionOrigin, ArtifactRevisionValue,
};
use agenturm_store::{WorkspaceGitDiff, WorkspaceGitSnapshot};
use std::path::Path;

#[allow(dead_code)] // Exposed for explicit orchestrator wiring; nothing invokes it implicitly.
const WORKSPACE_REVISION_ARTIFACT_KIND: &str = "git_commit";

/// Explicit consent to observe a selected Git workspace revision. Without
/// this opt-in no Git process is run and no workspace metadata is read.
#[allow(dead_code)] // Exposed for explicit orchestrator wiring; nothing invokes it implicitly.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WorkspaceObservationOptIn {
    Explicit,
}

/// Observe the current revision of one explicitly selected workspace after an
/// explicit opt-in, using the existing bounded Git safety controls. The result
/// carries no path and no inferred link to any earlier command or check: a
/// later checkout observation can never retroactively validate an old fact.
#[allow(dead_code)] // Exposed for explicit orchestrator wiring; nothing invokes it implicitly.
pub(super) fn capture_artifact_revision(
    selected_workspace: &Path,
    opt_in: Option<WorkspaceObservationOptIn>,
) -> Result<ArtifactRevisionObservation, String> {
    if opt_in != Some(WorkspaceObservationOptIn::Explicit) {
        return Err("Explicit opt-in is required to observe a selected Git workspace".into());
    }
    let snapshot = capture(selected_workspace)?;
    let revision = match snapshot.head_commit {
        Some(head) => ArtifactRevisionValue::Known(head),
        None => ArtifactRevisionValue::Unknown,
    };
    let observation = ArtifactRevisionObservation {
        artifact_kind: WORKSPACE_REVISION_ARTIFACT_KIND.into(),
        revision,
        origin: ArtifactRevisionOrigin::AuthorizedWorkspaceCapture,
        linked_fact: None,
    };
    if !observation.is_valid() {
        return Err("Captured workspace revision metadata is invalid".into());
    }
    Ok(observation)
}

pub(super) fn capture(directory: &Path) -> Result<WorkspaceGitSnapshot, String> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        unix::capture(directory, false).map(|(snapshot, _)| snapshot)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = directory;
        Err("Git workspace capture is available on Linux and macOS".into())
    }
}

pub(super) fn capture_with_diff(
    directory: &Path,
) -> Result<(WorkspaceGitSnapshot, WorkspaceGitDiff), String> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let (snapshot, diff) = unix::capture(directory, true)?;
        Ok((
            snapshot,
            diff.expect("explicit patch capture returned a patch"),
        ))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = directory;
        Err("Git patch capture is available on Linux and macOS".into())
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unix {
    use super::*;
    use agenturm_store::MAX_WORKSPACE_GIT_DIFF_BYTES;
    use rustix::fs::{Mode, OFlags, fcntl_setfl, open, openat};
    use std::collections::BTreeSet;
    use std::ffi::OsStr;
    use std::fs::{self, DirBuilder, File, OpenOptions};
    use std::io::{ErrorKind, Read, Write};
    use std::os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        process::CommandExt,
    };
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, ExitStatus, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    const CAPTURE_TIMEOUT: Duration = Duration::from_secs(4);
    const MAX_OUTPUT: usize = 256 * 1024;
    const MAX_INDEX: u64 = 16 * 1024 * 1024;
    const MAX_PATCH_INPUT: u64 = 8 * 1024 * 1024;
    const MAX_PATCH_PATHS: usize = 64;
    const MAX_WORKTREE_PATH: usize = 4096;

    #[derive(Clone)]
    struct GitBinary(PathBuf);

    impl GitBinary {
        fn locate() -> Result<Self, String> {
            let path = std::env::var_os("PATH");
            let search = git_search_dirs(path.as_deref());
            Self::locate_in(&search)
        }

        fn locate_in(dirs: &[PathBuf]) -> Result<Self, String> {
            let mut denied = false;
            for dir in dirs {
                if !dir.is_absolute() {
                    continue;
                }
                let candidate = dir.join("git");
                match fs::metadata(&candidate) {
                    Ok(metadata) if metadata.is_file() => {
                        if metadata.mode() & 0o111 == 0 {
                            denied = true;
                            continue;
                        }
                        return Ok(Self(candidate));
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == ErrorKind::PermissionDenied => denied = true,
                    Err(_) => {}
                }
            }
            if denied {
                Err("Git executable is not accessible".into())
            } else {
                Err("Git is not available; install Git to capture workspace state".into())
            }
        }

        #[cfg(test)]
        fn at(path: PathBuf) -> Self {
            Self(path)
        }
    }

    fn git_search_dirs(path: Option<&OsStr>) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        if let Some(path) = path {
            for entry in std::env::split_paths(path) {
                if entry.is_absolute() && !dirs.contains(&entry) {
                    dirs.push(entry);
                }
            }
        }
        // Empty or minimal PATH environments (including the packaged macOS
        // verifier) still resolve system Git explicitly, never a relative or
        // current-directory entry.
        for fallback in ["/usr/bin", "/bin"] {
            let fallback = PathBuf::from(fallback);
            if !dirs.contains(&fallback) {
                dirs.push(fallback);
            }
        }
        dirs
    }

    fn validate_directory(directory: &Path) -> Result<(), String> {
        if !directory.is_absolute() {
            return Err("Select an absolute local Git worktree directory".into());
        }
        if directory.as_os_str().len() > MAX_WORKTREE_PATH {
            return Err("The selected Git worktree path is too long".into());
        }
        if directory
            .as_os_str()
            .as_bytes()
            .iter()
            .any(|byte| *byte < 0x20 || *byte == 0x7f)
        {
            return Err("The selected Git worktree path contains control characters".into());
        }
        match fs::metadata(directory) {
            Ok(metadata) if metadata.is_dir() => Ok(()),
            Ok(_) => Err("The selected workspace path is not a directory".into()),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                Err("The selected Git worktree directory is unavailable".into())
            }
            Err(error) if error.kind() == ErrorKind::PermissionDenied => {
                Err("The selected Git worktree directory is not accessible".into())
            }
            Err(_) => Err("The selected Git worktree directory is unavailable".into()),
        }
    }

    pub(super) fn capture(
        directory: &Path,
        include_diff: bool,
    ) -> Result<(WorkspaceGitSnapshot, Option<WorkspaceGitDiff>), String> {
        let binary = GitBinary::locate()?;
        capture_with_binary(&binary, directory, include_diff, CAPTURE_TIMEOUT)
    }

    fn capture_with_binary(
        binary: &GitBinary,
        directory: &Path,
        include_diff: bool,
        timeout: Duration,
    ) -> Result<(WorkspaceGitSnapshot, Option<WorkspaceGitDiff>), String> {
        validate_directory(directory)?;
        let deadline = Instant::now() + timeout;
        let (status, paths) = git(
            binary,
            directory,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--show-toplevel",
                "--git-path",
                "index",
                "--git-path",
                "objects",
                "--show-object-format",
            ],
            None,
            deadline,
        )?;
        if !status.success() {
            return Err("The selected directory is not a readable Git worktree".into());
        }
        let paths = std::str::from_utf8(&paths).map_err(|_| "Git worktree paths must be UTF-8")?;
        let fields = paths
            .strip_suffix('\n')
            .unwrap_or(paths)
            .split('\n')
            .collect::<Vec<_>>();
        let [root, index, objects, format] = fields.as_slice() else {
            return Err("Git worktree returned unexpected paths".into());
        };
        if [root, index, objects].iter().any(|path| {
            !Path::new(path).is_absolute()
                || path.len() > MAX_WORKTREE_PATH
                || path.chars().any(char::is_control)
        }) {
            return Err("Git worktree paths must be absolute and bounded".into());
        }
        let root_path = Path::new(root);
        let selected_path = fs::canonicalize(directory)
            .map_err(|_| "The selected Git worktree directory is unavailable")?;
        let canonical_root =
            fs::canonicalize(root_path).map_err(|_| "Git returned an unavailable worktree root")?;
        if !canonical_root.is_dir()
            || !selected_path.starts_with(&canonical_root)
            || fs::symlink_metadata(root_path.join(".git")).is_err()
        {
            return Err("Git returned a worktree root outside the selected project".into());
        }
        let digits = match *format {
            "sha1" => 40,
            "sha256" => 64,
            _ => return Err("Git worktree uses an unsupported object format".into()),
        };
        let branch = git_ref(
            binary,
            directory,
            &["symbolic-ref", "--quiet", "HEAD"],
            deadline,
        )?
        .map(|reference| {
            reference
                .strip_prefix("refs/heads/")
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| "Git HEAD refers to an unsupported reference".to_owned())
        })
        .transpose()?;
        let head_commit = git_ref(
            binary,
            directory,
            &["rev-parse", "--verify", "--quiet", "HEAD"],
            deadline,
        )?;
        if head_commit.as_ref().is_some_and(|head| {
            head.len() != digits
                || !head
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        }) || (head_commit.is_none() && branch.is_none())
        {
            return Err("Git did not return a valid HEAD commit or unborn branch".into());
        }

        // Read the real index, objects and worktree against a private detached
        // Git directory. Its fixed configuration excludes repository-defined
        // hooks, fsmonitor, diff programs and content conversion filters.
        let scratch = Scratch::new(format, head_commit.as_deref())?;
        let root = root_path;
        let index = Path::new(index);
        let copied_index = scratch.0.join("index");
        let index_stamp = if include_diff {
            let (status, shared) = git(
                binary,
                directory,
                &["rev-parse", "--shared-index-path"],
                None,
                deadline,
            )?;
            if !status.success() || !shared.is_empty() {
                return Err("Git patch capture requires a regular, unsplit index".into());
            }
            Some(copy_index(index, &copied_index)?)
        } else {
            None
        };
        let files = GitFiles {
            directory: &scratch.0,
            root,
            index: if include_diff { &copied_index } else { index },
            objects: Path::new(objects),
        };
        let (status, changes) = git(
            binary,
            root,
            &[
                "status",
                "--porcelain=v1",
                "-z",
                "--no-renames",
                "--untracked-files=all",
                "--ignore-submodules=all",
            ],
            Some(files),
            deadline,
        )?;
        if !status.success() {
            return Err(
                "Git could not summarize this worktree without custom configuration".into(),
            );
        }
        let (staged_changes, unstaged_changes, untracked_files) = change_counts(&changes)?;
        let diff = if let Some(index_stamp) = index_stamp {
            let diff = capture_diff(files, &changes, digits, binary, deadline)?;
            if named_stamp(index)? != index_stamp
                || git_ref(
                    binary,
                    directory,
                    &["symbolic-ref", "--quiet", "HEAD"],
                    deadline,
                )?
                .as_deref()
                    != branch
                        .as_deref()
                        .map(|branch| format!("refs/heads/{branch}"))
                        .as_deref()
                || git_ref(
                    binary,
                    directory,
                    &["rev-parse", "--verify", "--quiet", "HEAD"],
                    deadline,
                )? != head_commit
            {
                return Err(
                    "Git HEAD or index changed during patch capture. Retry the snapshot.".into(),
                );
            }
            Some(diff)
        } else {
            None
        };
        let captured_at_unix_ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|time| u64::try_from(time.as_nanos()).ok())
            .ok_or("Cannot timestamp the Git snapshot")?;
        Ok((
            WorkspaceGitSnapshot {
                repository_root: root.to_string_lossy().into(),
                branch,
                head_commit,
                staged_changes,
                unstaged_changes,
                untracked_files,
                captured_at_unix_ns,
            },
            diff,
        ))
    }

    fn git_ref(
        binary: &GitBinary,
        directory: &Path,
        args: &[&str],
        deadline: Instant,
    ) -> Result<Option<String>, String> {
        let (status, output) = git(binary, directory, args, None, deadline)?;
        if status.code() == Some(1) && output.is_empty() {
            return Ok(None);
        }
        if !status.success() {
            return Err("Git could not read the current reference".into());
        }
        let text = String::from_utf8(output).map_err(|_| "Git reference is not UTF-8")?;
        let text = text.strip_suffix('\n').unwrap_or(&text);
        if text.is_empty() || text.len() > 256 || text.chars().any(char::is_control) {
            return Err("Git reference is invalid or too long".into());
        }
        Ok(Some(text.to_owned()))
    }

    fn change_counts(changes: &[u8]) -> Result<(u32, u32, u32), String> {
        let mut staged = 0;
        let mut unstaged = 0;
        let mut untracked = 0;
        if !changes.is_empty() && changes.last() != Some(&0) {
            return Err("Git status returned a truncated record".into());
        }
        for row in changes
            .split(|&byte| byte == 0)
            .filter(|row| !row.is_empty())
        {
            match row {
                [b'?', b'?', b' ', path @ ..] if !path.is_empty() => untracked += 1,
                [index, worktree, b' ', path @ ..]
                    if !path.is_empty()
                        && [index, worktree]
                            .iter()
                            .all(|code| b" MADTUC".contains(code)) =>
                {
                    staged += u32::from(*index != b' ');
                    unstaged += u32::from(*worktree != b' ');
                }
                _ => return Err("Git status returned an unsupported record".into()),
            }
        }
        Ok((staged, unstaged, untracked))
    }

    #[derive(Eq, PartialEq)]
    struct FileStamp {
        device: u64,
        inode: u64,
        size: u64,
        modified: (i64, i64),
        changed: (i64, i64),
        mode: u32,
    }

    fn stamp(metadata: &fs::Metadata) -> Result<FileStamp, String> {
        if !metadata.is_file() {
            return Err("Git patch inputs must be regular files".into());
        }
        Ok(FileStamp {
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
            mode: metadata.mode(),
        })
    }

    fn named_stamp(path: &Path) -> Result<Option<FileStamp>, String> {
        match fs::symlink_metadata(path) {
            Ok(metadata) => stamp(&metadata).map(Some),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(_) => Err("Cannot verify Git index identity".into()),
        }
    }

    fn copy_index(path: &Path, destination: &Path) -> Result<Option<FileStamp>, String> {
        let file = match open(
            path,
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW,
            Mode::empty(),
        ) {
            Ok(fd) => File::from(fd),
            Err(rustix::io::Errno::NOENT) => return Ok(None),
            Err(_) => return Err("Cannot open the selected Git index".into()),
        };
        let identity = copy_file(file, destination, MAX_INDEX)?;
        if named_stamp(path)?.as_ref() != Some(&identity) {
            return Err("Git index changed during patch capture. Retry the snapshot.".into());
        }
        Ok(Some(identity))
    }

    fn copy_file(file: File, destination: &Path, limit: u64) -> Result<FileStamp, String> {
        let failure = |_| "Cannot copy a Git patch input into the private capture directory";
        let identity = stamp(&file.metadata().map_err(failure)?)?;
        if identity.size > limit {
            return Err("Git patch input exceeds its size limit".into());
        }
        let mode = if identity.mode & 0o100 == 0 {
            0o600
        } else {
            0o700
        };
        let mut output = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(mode)
            .open(destination)
            .map_err(failure)?;
        let copied = std::io::copy(&mut (&file).take(limit + 1), &mut output).map_err(failure)?;
        if copied != identity.size || stamp(&file.metadata().map_err(failure)?)? != identity {
            return Err("A Git patch input changed during capture. Retry the snapshot.".into());
        }
        Ok(identity)
    }

    fn capture_diff(
        files: GitFiles<'_>,
        changes: &[u8],
        digits: usize,
        binary: &GitBinary,
        deadline: Instant,
    ) -> Result<WorkspaceGitDiff, String> {
        let projected = files.directory.join("patch-worktree");
        fs::create_dir(&projected).map_err(|_| "Cannot create private Git patch worktree")?;
        let (paths, remaining) = project_worktree(files.root, &projected, changes)?;
        let projected = GitFiles {
            root: &projected,
            ..files
        };
        let mut blobs = BTreeSet::new();
        let staged_records = diff(binary, projected, true, false, &[], deadline, MAX_OUTPUT)?;
        add_blob_ids(&staged_records, digits, &mut blobs)?;
        if !paths.is_empty() {
            let unstaged_records = diff(
                binary, projected, false, false, &paths, deadline, MAX_OUTPUT,
            )?;
            add_blob_ids(&unstaged_records, digits, &mut blobs)?;
        }
        verify_blob_sizes(binary, projected, &blobs, remaining, deadline)?;
        let maximum = MAX_WORKSPACE_GIT_DIFF_BYTES;
        let staged = diff(binary, projected, true, true, &[], deadline, maximum)?;
        let unstaged = if paths.is_empty() {
            Vec::new()
        } else {
            diff(
                binary,
                projected,
                false,
                true,
                &paths,
                deadline,
                maximum - staged.len(),
            )?
        };
        let utf8 = |_| "Git patch text must be UTF-8";
        Ok(WorkspaceGitDiff {
            staged: String::from_utf8(staged).map_err(utf8)?,
            unstaged: String::from_utf8(unstaged).map_err(utf8)?,
        })
    }

    fn project_worktree<'a>(
        root: &Path,
        projected: &Path,
        changes: &'a [u8],
    ) -> Result<(Vec<&'a OsStr>, u64), String> {
        let mut paths = Vec::new();
        let mut changed = 0;
        let mut remaining = MAX_PATCH_INPUT;
        for row in changes
            .split(|&byte| byte == 0)
            .filter(|row| !row.is_empty())
        {
            let [index, worktree, b' ', name @ ..] = row else {
                return Err("Git returned an invalid patch candidate".into());
            };
            if *index == b'?' {
                continue;
            }
            changed += 1;
            if changed > MAX_PATCH_PATHS || [index, worktree].contains(&&b'U') {
                return Err("Git patch capture requires at most 64 changed, merged paths".into());
            }
            if *worktree == b' ' {
                continue;
            }
            let name = OsStr::from_bytes(name);
            let path = Path::new(name);
            let member = worktree_file(root, path)?;
            if *worktree == b'D' {
                if member.is_some() {
                    return Err("A deleted Git path reappeared during patch capture".into());
                }
            } else {
                let file = member.ok_or("A Git path disappeared during patch capture")?;
                let destination = projected.join(path);
                fs::create_dir_all(destination.parent().expect("projection has a parent"))
                    .map_err(|_| "Cannot create a private Git patch directory")?;
                remaining -= copy_file(file, &destination, remaining)?.size;
            }
            paths.push(name);
        }
        Ok((paths, remaining))
    }

    fn worktree_file(root: &Path, path: &Path) -> Result<Option<File>, String> {
        let unavailable = "Cannot open a Git patch path without following links";
        // Git emits slash-delimited paths. Check the original bytes because
        // Path::components normalizes repeated separators and interior dots.
        let mut parts = path
            .as_os_str()
            .as_bytes()
            .split(|&byte| byte == b'/')
            .peekable();
        let directories = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mut directory = open(root, directories, Mode::empty()).map_err(|_| unavailable)?;
        while let Some(part) = parts.next() {
            if part.is_empty()
                || part == b"."
                || part == b".."
                || part.eq_ignore_ascii_case(b".git")
            {
                return Err("Invalid Git patch path".into());
            }
            let last = parts.peek().is_none();
            let flags = if last {
                OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC
            } else {
                directories
            };
            match openat(&directory, OsStr::from_bytes(part), flags, Mode::empty()) {
                Ok(fd) if last => return Ok(Some(File::from(fd))),
                Ok(fd) => directory = fd,
                Err(rustix::io::Errno::NOENT) => return Ok(None),
                Err(_) => return Err(unavailable.into()),
            }
        }
        Err("Invalid Git patch path".into())
    }

    fn diff(
        binary: &GitBinary,
        files: GitFiles<'_>,
        staged: bool,
        patch: bool,
        paths: &[&OsStr],
        deadline: Instant,
        limit: usize,
    ) -> Result<Vec<u8>, String> {
        let mut args: Vec<&OsStr> = [
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--ignore-submodules=all",
            "--no-color",
            "--no-abbrev",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--diff-algorithm=myers",
            if patch { "--patch" } else { "--raw" },
        ]
        .into_iter()
        .map(OsStr::new)
        .collect();
        if !patch {
            args.push(OsStr::new("-z"));
        }
        if staged {
            args.push(OsStr::new("--cached"));
        }
        args.push(OsStr::new("--"));
        args.extend_from_slice(paths);
        let (status, value) = git_bounded(
            binary,
            files.root,
            &args,
            Some(files),
            deadline,
            limit,
            Stdio::null(),
        )?;
        if !status.success() {
            return Err("Git could not capture a patch with private configuration".into());
        }
        Ok(value)
    }

    fn add_blob_ids(
        records: &[u8],
        digits: usize,
        blobs: &mut BTreeSet<String>,
    ) -> Result<(), String> {
        let invalid = "Git patch contains unsupported or unmerged entries";
        let records = if records.is_empty() {
            return Ok(());
        } else {
            records.strip_suffix(&[0]).ok_or(invalid)?
        };
        let mut fields = records.split(|&byte| byte == 0);
        let mut paths = 0;
        while let Some(record) = fields.next() {
            paths += 1;
            if paths > MAX_PATCH_PATHS || fields.next().is_none_or(|path| path.is_empty()) {
                return Err(invalid.into());
            }
            for id in parse_diff_record(record).ok_or(invalid)? {
                if id.len() != digits || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    return Err(invalid.into());
                }
                if id.bytes().any(|byte| byte != b'0') {
                    blobs.insert(id.to_owned());
                }
            }
        }
        Ok(())
    }

    fn parse_diff_record(record: &[u8]) -> Option<[&str; 2]> {
        let text = std::str::from_utf8(record).ok()?.strip_prefix(':')?;
        let mut fields = text.split(' ');
        let (old, new, old_id, new_id, status) = (
            fields.next()?,
            fields.next()?,
            fields.next()?,
            fields.next()?,
            fields.next()?,
        );
        if fields.next().is_some()
            || ![old, new]
                .iter()
                .all(|mode| matches!(*mode, "000000" | "100644" | "100755"))
            || !["A", "D", "M"].contains(&status)
        {
            return None;
        }
        Some([old_id, new_id])
    }

    fn verify_blob_sizes(
        binary: &GitBinary,
        files: GitFiles<'_>,
        blobs: &BTreeSet<String>,
        mut remaining: u64,
        deadline: Instant,
    ) -> Result<(), String> {
        if blobs.is_empty() {
            return Ok(());
        }
        let unavailable = |_| "Cannot validate Git patch object sizes";
        let input = files.directory.join("patch-object-list");
        let mut contents = File::create_new(&input).map_err(unavailable)?;
        for id in blobs {
            writeln!(&mut contents, "{id}").map_err(unavailable)?;
        }
        drop(contents);
        let (status, output) = git_bounded(
            binary,
            files.root,
            &[
                "cat-file",
                "--batch-check=%(objectname) %(objecttype) %(objectsize)",
            ],
            Some(files),
            deadline,
            MAX_PATCH_PATHS * 4 * 96,
            File::open(input).map_err(unavailable)?.into(),
        )?;
        let malformed = "Invalid Git object size response";
        if !status.success() {
            return Err(malformed.into());
        }
        let mut lines = std::str::from_utf8(&output).map_err(|_| malformed)?.lines();
        for id in blobs {
            let mut fields = lines.next().ok_or(malformed)?.split(' ');
            if fields.next() != Some(id) || fields.next() != Some("blob") {
                return Err(malformed.into());
            }
            let size = fields
                .next()
                .ok_or(malformed)?
                .parse::<u64>()
                .map_err(|_| malformed)?;
            if fields.next().is_some() {
                return Err(malformed.into());
            }
            remaining = remaining
                .checked_sub(size)
                .ok_or("Git patch inputs exceed 8 MiB")?;
        }
        if lines.next().is_some() {
            return Err(malformed.into());
        }
        Ok(())
    }

    #[derive(Clone, Copy)]
    struct GitFiles<'a> {
        directory: &'a Path,
        root: &'a Path,
        index: &'a Path,
        objects: &'a Path,
    }

    fn git(
        binary: &GitBinary,
        directory: &Path,
        args: &[impl AsRef<OsStr>],
        files: Option<GitFiles<'_>>,
        deadline: Instant,
    ) -> Result<(ExitStatus, Vec<u8>), String> {
        git_bounded(
            binary,
            directory,
            args,
            files,
            deadline,
            MAX_OUTPUT,
            Stdio::null(),
        )
    }

    fn git_bounded(
        binary: &GitBinary,
        directory: &Path,
        args: &[impl AsRef<OsStr>],
        files: Option<GitFiles<'_>>,
        deadline: Instant,
        limit: usize,
        input: Stdio,
    ) -> Result<(ExitStatus, Vec<u8>), String> {
        if Instant::now() >= deadline {
            return Err("Git workspace capture timed out".into());
        }
        let mut command = Command::new(&binary.0);
        command
            .current_dir(directory)
            .env_clear()
            .env("LC_ALL", "C")
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_LITERAL_PATHSPECS", "1")
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_PROTOCOL_FROM_USER", "0")
            .args([
                "--no-pager",
                "--no-optional-locks",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "diff.external=",
                "-c",
                "core.attributesFile=/dev/null",
            ])
            .args(args)
            .stdin(input)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0);
        if let Some(files) = files {
            command
                .env("GIT_DIR", files.directory)
                .env("GIT_WORK_TREE", files.root)
                .env("GIT_INDEX_FILE", files.index)
                .env("GIT_OBJECT_DIRECTORY", files.objects);
        }
        let mut child = command.spawn().map_err(|error| match error.kind() {
            ErrorKind::NotFound => "Git is not available",
            ErrorKind::PermissionDenied => {
                "Cannot access Git or the selected worktree: permission denied"
            }
            _ => "Cannot start local Git",
        })?;
        let mut stdout = child.stdout.take().expect("Git output is piped");
        if fcntl_setfl(&stdout, OFlags::NONBLOCK).is_err() {
            return stop(child, "Cannot bound Git output");
        }
        let mut bytes = Vec::new();
        let mut chunk = [0u8; 8192];
        let mut status = None;
        let mut eof = false;
        loop {
            if Instant::now() >= deadline {
                return stop(child, "Git workspace capture timed out");
            }
            if !eof {
                match stdout.read(&mut chunk) {
                    Ok(0) => eof = true,
                    Ok(count) if bytes.len() + count <= limit => {
                        bytes.extend_from_slice(&chunk[..count]);
                        continue;
                    }
                    Ok(_) => return stop(child, "Git workspace capture exceeds its output limit"),
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                    Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => return stop(child, "Cannot read Git output"),
                }
            }
            if status.is_none() {
                status = match child.try_wait() {
                    Ok(status) => status,
                    Err(_) => return stop(child, "Cannot check Git workspace capture"),
                };
            }
            if let Some(status) = status
                && eof
            {
                return Ok((status, bytes));
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn stop<T>(mut child: Child, message: &str) -> Result<T, String> {
        if let Ok(pid) = i32::try_from(child.id()) {
            // Each Git process starts in its own process group so a timeout
            // also stops descendants that kept the output pipe open.
            let _ = unsafe { libc::kill(-pid, libc::SIGKILL) };
        }
        let _ = child.kill();
        let _ = thread::Builder::new()
            .name("agenturm-git-reaper".into())
            .spawn(move || {
                let _ = child.wait();
            });
        Err(message.into())
    }

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(format: &str, head: Option<&str>) -> Result<Self, String> {
            static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);
            let id = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
            let parent = std::env::temp_dir();
            let path = parent.join(format!("agenturm-git-{}-{id}", std::process::id()));
            DirBuilder::new()
                .mode(0o700)
                .create(&path)
                .map_err(|_| "Cannot create private Git capture directory")?;
            let scratch = Self(path);
            let config = if format == "sha256" {
                "[core]\nrepositoryformatversion = 1\n[extensions]\nobjectformat = sha256\n"
            } else {
                "[core]\nrepositoryformatversion = 0\n"
            };
            fs::create_dir(scratch.0.join("refs"))
                .and_then(|()| fs::write(scratch.0.join("config"), config))
                .and_then(|()| {
                    fs::write(
                        scratch.0.join("HEAD"),
                        format!("{}\n", head.unwrap_or("ref: refs/heads/agenturm-unborn")),
                    )
                })
                .map_err(|_| "Cannot initialize private Git capture directory")?;
            Ok(scratch)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::collections::BTreeMap;
        use std::os::unix::fs::PermissionsExt;

        fn git_binary() -> PathBuf {
            GitBinary::locate().unwrap().0
        }

        fn run_git(directory: &Path, args: &[&str]) -> Vec<u8> {
            let output = Command::new(git_binary())
                .current_dir(directory)
                .env_clear()
                .env(
                    "PATH",
                    std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
                )
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_OPTIONAL_LOCKS", "0")
                .env("LC_ALL", "C")
                .args([
                    "--no-optional-locks",
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=fixture@example.test",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            output.stdout
        }

        fn git_text(directory: &Path, args: &[&str]) -> String {
            String::from_utf8(run_git(directory, args))
                .unwrap()
                .trim()
                .to_owned()
        }

        fn init_repo(directory: &Path, branch: &str) {
            fs::create_dir_all(directory).unwrap();
            run_git(directory, &["init", "-q"]);
            let reference = format!("refs/heads/{branch}");
            run_git(directory, &["symbolic-ref", "HEAD", &reference]);
        }

        fn commit_file(directory: &Path, name: &str, contents: &str, message: &str) {
            fs::write(directory.join(name), contents).unwrap();
            run_git(directory, &["add", name]);
            run_git(directory, &["commit", "-q", "-m", message]);
        }

        fn status_bytes(directory: &Path) -> Vec<u8> {
            run_git(
                directory,
                &[
                    "-c",
                    "core.hooksPath=/dev/null",
                    "-c",
                    "core.fsmonitor=false",
                    "-c",
                    "diff.external=",
                    "-c",
                    "filter.fixture.clean=",
                    "-c",
                    "filter.fixture.required=false",
                    "status",
                    "--porcelain=v1",
                    "-z",
                    "--untracked-files=all",
                    "--ignore-submodules=all",
                ],
            )
        }

        fn tree_state(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
            fn visit(root: &Path, current: &Path, state: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
                for entry in fs::read_dir(current).unwrap() {
                    let path = entry.unwrap().path();
                    let relative = path.strip_prefix(root).unwrap().to_path_buf();
                    let metadata = fs::symlink_metadata(&path).unwrap();
                    if metadata.is_dir() {
                        state.insert(relative, None);
                        visit(root, &path, state);
                    } else if metadata.file_type().is_symlink() {
                        let target = fs::read_link(&path).unwrap();
                        state.insert(
                            relative,
                            Some(target.to_string_lossy().into_owned().into_bytes()),
                        );
                    } else {
                        state.insert(relative, Some(fs::read(&path).unwrap()));
                    }
                }
            }
            let mut state = BTreeMap::new();
            visit(root, root, &mut state);
            state
        }

        fn write_script(path: &Path, body: &str) {
            fs::write(path, body).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }

        fn canonical(path: &Path) -> PathBuf {
            fs::canonicalize(path).unwrap()
        }

        #[test]
        fn workspace_revision_capture_requires_explicit_opt_in_and_keeps_path_private() {
            let fixture = Scratch::new("sha1", None).unwrap();
            let repo = fixture.0.join("selected workspace – synthetic");
            init_repo(&repo, "fixture");
            commit_file(&repo, "tracked.txt", "synthetic\n", "initial");
            let head = git_text(&repo, &["rev-parse", "HEAD"]);
            let tree_before = tree_state(&repo);
            let status_before = status_bytes(&repo);

            let refused = super::super::capture_artifact_revision(&repo, None).unwrap_err();
            assert!(refused.contains("opt-in"), "{refused}");
            let refused_explicit_false =
                super::super::capture_artifact_revision(Path::new("relative-workspace"), None)
                    .unwrap_err();
            assert!(
                refused_explicit_false.contains("opt-in"),
                "{refused_explicit_false}"
            );

            let observed = super::super::capture_artifact_revision(
                &repo,
                Some(super::super::WorkspaceObservationOptIn::Explicit),
            )
            .unwrap();
            assert_eq!(observed.artifact_kind, "git_commit");
            assert_eq!(
                observed.origin,
                ArtifactRevisionOrigin::AuthorizedWorkspaceCapture
            );
            assert_eq!(
                observed.revision,
                ArtifactRevisionValue::Known(head.clone())
            );
            assert!(observed.linked_fact.is_none());
            let encoded = serde_json::to_string(&observed).unwrap();
            assert!(encoded.contains(&head));
            assert!(!encoded.contains("selected workspace"));
            assert!(!encoded.contains("tracked.txt"));
            assert!(!encoded.contains(&fixture.0.to_string_lossy().to_string()));
            assert_eq!(tree_state(&repo), tree_before);
            assert_eq!(status_bytes(&repo), status_before);

            let relative = super::super::capture_artifact_revision(
                Path::new("relative-workspace"),
                Some(super::super::WorkspaceObservationOptIn::Explicit),
            )
            .unwrap_err();
            assert!(relative.contains("absolute"), "{relative}");
        }

        #[test]
        fn workspace_revision_capture_keeps_unborn_revision_unknown() {
            let fixture = Scratch::new("sha1", None).unwrap();
            let repo = fixture.0.join("unborn workspace");
            init_repo(&repo, "trunk");
            let observed = super::super::capture_artifact_revision(
                &repo,
                Some(super::super::WorkspaceObservationOptIn::Explicit),
            )
            .unwrap();
            assert_eq!(observed.artifact_kind, "git_commit");
            assert_eq!(
                observed.origin,
                ArtifactRevisionOrigin::AuthorizedWorkspaceCapture
            );
            assert_eq!(observed.revision, ArtifactRevisionValue::Unknown);
            assert_eq!(observed.revision.known_token(), None);
            assert!(observed.linked_fact.is_none());
        }

        #[test]
        fn status_counts_use_both_git_columns_and_skip_path_content() {
            assert_eq!(
                change_counts(b"MM detail\nname\0A  staged\0 D changed\0?? untracked\0").unwrap(),
                (2, 2, 1)
            );
            assert!(change_counts(b"?? truncated").is_err());
        }

        #[test]
        fn captures_unclean_worktree_without_running_configured_programs() {
            let fixture = Scratch::new("sha1", None).unwrap();
            let directory = fixture.0.join("fixture");
            fs::create_dir(&directory).unwrap();
            let command = |args: &[&str]| {
                assert!(
                    Command::new(git_binary())
                        .current_dir(&directory)
                        .env_clear()
                        .env(
                            "PATH",
                            std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into())
                        )
                        .env("GIT_CONFIG_NOSYSTEM", "1")
                        .env("GIT_CONFIG_GLOBAL", "/dev/null")
                        .env("GIT_OPTIONAL_LOCKS", "0")
                        .args([
                            "--no-optional-locks",
                            "-c",
                            "user.name=Fixture",
                            "-c",
                            "user.email=fixture@example.test",
                        ])
                        .args(args)
                        .output()
                        .unwrap()
                        .status
                        .success()
                );
            };
            command(&["init", "-b", "fixture"]);
            assert_eq!(super::super::capture(&directory).unwrap().head_commit, None);

            fs::write(directory.join(".gitattributes"), "*.txt filter=fixture\n").unwrap();
            fs::write(directory.join("base.txt"), "base\n").unwrap();
            fs::write(directory.join("staged.txt"), "staged\n").unwrap();
            command(&["add", "."]);
            command(&["commit", "-m", "Fixture"]);
            fs::write(directory.join("staged.txt"), "new staged value\n").unwrap();
            command(&["add", "staged.txt"]);
            fs::write(directory.join("base.txt"), "modified worktree value\n").unwrap();
            fs::write(directory.join("untracked.txt"), "untracked value\n").unwrap();

            let sentinel = fixture.0.join("external-command-ran");
            let external = format!("touch {}", sentinel.display());
            command(&["config", "filter.fixture.clean", &external]);
            command(&["config", "filter.fixture.required", "true"]);
            command(&["config", "core.fsmonitor", &external]);
            command(&["config", "diff.external", &external]);
            let config_before = fs::read(directory.join(".git/config")).unwrap();
            let status_before = status_bytes(&directory);

            let snapshot = super::super::capture(&directory).unwrap();
            assert_eq!(
                canonical(Path::new(&snapshot.repository_root)),
                canonical(&directory)
            );
            assert_eq!(snapshot.branch.as_deref(), Some("fixture"));
            assert_eq!(snapshot.head_commit.unwrap().len(), 40);
            assert_eq!(snapshot.staged_changes, 1);
            assert_eq!(snapshot.unstaged_changes, 1);
            assert_eq!(snapshot.untracked_files, 1);
            let (_, patch) = super::super::capture_with_diff(&directory).unwrap();
            assert!(patch.staged.contains("+new staged value"));
            assert!(!patch.staged.contains("modified worktree value"));
            assert!(patch.unstaged.contains("+modified worktree value"));
            assert!(!patch.unstaged.contains("untracked value"));
            assert!(!sentinel.exists());
            assert_eq!(
                fs::read(directory.join(".git/config")).unwrap(),
                config_before
            );
            assert_eq!(status_bytes(&directory), status_before);
        }

        #[test]
        fn unborn_and_detached_heads_are_captured_with_staged_diff() {
            let fixture = Scratch::new("sha1", None).unwrap();
            let repo = fixture.0.join("unborn repo – '$literal' (α)");
            init_repo(&repo, "trunk");
            let nested = repo.join("nested");
            fs::create_dir(&nested).unwrap();
            fs::write(repo.join("staged.txt"), "unborn staged value\n").unwrap();
            run_git(&repo, &["add", "staged.txt"]);
            let tree_before = tree_state(&repo);
            let status_before = status_bytes(&repo);

            let (snapshot, diff) = super::capture(&nested, true).unwrap();
            assert_eq!(
                canonical(Path::new(&snapshot.repository_root)),
                canonical(&repo)
            );
            assert_eq!(snapshot.branch.as_deref(), Some("trunk"));
            assert_eq!(snapshot.head_commit, None);
            assert_eq!(snapshot.staged_changes, 1);
            assert_eq!(snapshot.unstaged_changes, 0);
            assert_eq!(snapshot.untracked_files, 0);
            assert!(diff.unwrap().staged.contains("+unborn staged value"));
            assert_eq!(tree_state(&repo), tree_before);
            assert_eq!(status_bytes(&repo), status_before);

            run_git(&repo, &["commit", "-q", "-m", "initial"]);
            let commit = git_text(&repo, &["rev-parse", "HEAD"]);
            let snapshot = super::super::capture(&repo).unwrap();
            assert_eq!(snapshot.branch.as_deref(), Some("trunk"));
            assert_eq!(snapshot.head_commit.as_deref(), Some(commit.as_str()));

            run_git(&repo, &["checkout", "-q", "--detach", "HEAD"]);
            let status_before = status_bytes(&repo);
            let tree_before = tree_state(&repo);
            let snapshot = super::super::capture(&nested).unwrap();
            assert_eq!(snapshot.branch, None);
            assert_eq!(snapshot.head_commit.as_deref(), Some(commit.as_str()));
            assert_eq!(tree_state(&repo), tree_before);
            assert_eq!(status_bytes(&repo), status_before);
        }

        #[test]
        fn linked_worktree_and_overlapping_basename_select_the_exact_root() {
            let fixture = Scratch::new("sha1", None).unwrap();
            let root = fixture.0.clone();
            let main = root.join("main repo – ünïcode '$literal' !");
            init_repo(&main, "main");
            commit_file(&main, "tracked.txt", "original\n", "initial");

            let decoy = root.join("left side – ünïcode").join("project");
            init_repo(&decoy, "decoy");
            commit_file(&decoy, "decoy.txt", "decoy\n", "decoy");

            let right = root.join("right side – ünïcode");
            fs::create_dir_all(&right).unwrap();
            let linked = right.join("project");
            run_git(
                &main,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "feature",
                    linked.to_str().unwrap(),
                ],
            );
            assert!(
                fs::symlink_metadata(linked.join(".git")).unwrap().is_file(),
                "linked worktrees use a .git file"
            );
            let nested = linked.join("nested dir (α) & $");
            fs::create_dir_all(&nested).unwrap();
            fs::write(linked.join("tracked.txt"), "linked modified\n").unwrap();
            fs::write(linked.join("staged.txt"), "linked staged\n").unwrap();
            run_git(&linked, &["add", "staged.txt"]);
            fs::write(linked.join("untracked.txt"), "untracked value\n").unwrap();

            let main_tree = tree_state(&main);
            let linked_tree = tree_state(&linked);
            let main_status = status_bytes(&main);
            let linked_status = status_bytes(&linked);
            let head = git_text(&linked, &["rev-parse", "HEAD"]);

            let (snapshot, diff) = super::capture(&nested, true).unwrap();
            assert_eq!(
                canonical(Path::new(&snapshot.repository_root)),
                canonical(&linked)
            );
            assert_eq!(snapshot.branch.as_deref(), Some("feature"));
            assert_eq!(snapshot.head_commit.as_deref(), Some(head.as_str()));
            assert_eq!(snapshot.staged_changes, 1);
            assert_eq!(snapshot.unstaged_changes, 1);
            assert_eq!(snapshot.untracked_files, 1);
            let diff = diff.unwrap();
            assert!(diff.staged.contains("+linked staged"));
            assert!(diff.unstaged.contains("+linked modified"));
            assert!(!diff.unstaged.contains("untracked value"));

            let decoy_snapshot = super::super::capture(&decoy).unwrap();
            assert_eq!(
                canonical(Path::new(&decoy_snapshot.repository_root)),
                canonical(&decoy)
            );
            assert_eq!(decoy_snapshot.branch.as_deref(), Some("decoy"));
            assert_ne!(
                canonical(Path::new(&decoy_snapshot.repository_root)),
                canonical(&linked)
            );

            assert_eq!(tree_state(&main), main_tree);
            assert_eq!(tree_state(&linked), linked_tree);
            assert_eq!(status_bytes(&main), main_status);
            assert_eq!(status_bytes(&linked), linked_status);
        }

        #[test]
        fn git_locator_uses_absolute_paths_and_reports_missing_or_denied() {
            let fixture = Scratch::new("sha1", None).unwrap();
            let empty = fixture.0.join("empty-bin");
            let fake_bin = fixture.0.join("fake-bin");
            fs::create_dir(&empty).unwrap();
            fs::create_dir(&fake_bin).unwrap();
            let fake = fake_bin.join("git");
            write_script(&fake, "#!/bin/sh\nexit 0\n");

            let dirs = git_search_dirs(Some(OsStr::new("relative::/custom/bin")));
            assert!(dirs.iter().all(|dir| dir.is_absolute()));
            assert!(dirs.contains(&PathBuf::from("/custom/bin")));
            assert!(dirs.contains(&PathBuf::from("/usr/bin")));
            assert!(dirs.contains(&PathBuf::from("/bin")));
            assert!(!dirs.iter().any(|dir| dir == Path::new("relative")));

            assert!(
                GitBinary::locate_in(&[PathBuf::from("relative")])
                    .err()
                    .unwrap()
                    .contains("not available")
            );
            assert!(
                GitBinary::locate_in(std::slice::from_ref(&empty))
                    .err()
                    .unwrap()
                    .contains("not available")
            );
            assert_eq!(
                GitBinary::locate_in(&[PathBuf::from("relative"), fake_bin])
                    .unwrap()
                    .0,
                fake
            );

            let denied_bin = fixture.0.join("denied-bin");
            fs::create_dir(&denied_bin).unwrap();
            let denied = denied_bin.join("git");
            fs::write(&denied, "#!/bin/sh\nexit 0\n").unwrap();
            fs::set_permissions(&denied, fs::Permissions::from_mode(0o600)).unwrap();
            assert!(
                GitBinary::locate_in(&[denied_bin])
                    .err()
                    .unwrap()
                    .contains("not accessible")
            );
        }

        #[test]
        fn missing_non_repository_relative_and_removed_worktrees_fail_explicitly() {
            let fixture = Scratch::new("sha1", None).unwrap();
            let plain = fixture.0.join("plain-directory");
            fs::create_dir(&plain).unwrap();
            assert!(
                super::super::capture(&plain)
                    .unwrap_err()
                    .contains("not a readable Git worktree")
            );
            assert!(
                super::super::capture(&fixture.0.join("missing"))
                    .unwrap_err()
                    .contains("unavailable")
            );
            assert!(
                super::super::capture(Path::new("relative-repository"))
                    .unwrap_err()
                    .contains("absolute")
            );
            let file = fixture.0.join("not-a-directory");
            fs::write(&file, "fixture").unwrap();
            assert!(
                super::super::capture(&file)
                    .unwrap_err()
                    .contains("not a directory")
            );

            let stale = fixture.0.join("stale-worktree");
            fs::create_dir(&stale).unwrap();
            fs::write(stale.join(".git"), "gitdir: /missing/agenturm/worktree\n").unwrap();
            assert!(
                super::super::capture(&stale)
                    .unwrap_err()
                    .contains("not a readable Git worktree")
            );

            let main = fixture.0.join("main");
            init_repo(&main, "main");
            commit_file(&main, "tracked.txt", "base\n", "initial");
            let linked = fixture.0.join("removed-worktree");
            run_git(
                &main,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "removed",
                    linked.to_str().unwrap(),
                ],
            );
            assert!(super::super::capture(&linked).is_ok());
            fs::remove_dir_all(&linked).unwrap();
            assert!(
                super::super::capture(&linked)
                    .unwrap_err()
                    .contains("unavailable")
            );

            let denied = fixture.0.join("denied");
            init_repo(&denied, "denied");
            commit_file(&denied, "tracked.txt", "base\n", "initial");
            fs::set_permissions(&denied, fs::Permissions::from_mode(0o000)).unwrap();
            let denied_access = super::super::capture(&denied);
            fs::set_permissions(&denied, fs::Permissions::from_mode(0o700)).unwrap();
            if unsafe { libc::geteuid() } != 0 {
                let error = denied_access.unwrap_err();
                assert!(
                    error.contains("permission denied")
                        || error.contains("not accessible")
                        || error.contains("unavailable"),
                    "{error}"
                );
            }
        }

        #[test]
        fn missing_promisor_objects_fail_without_fetching_or_running_transport_helpers() {
            let fixture = Scratch::new("sha1", None).unwrap();
            let repo = fixture.0.join("partial clone");
            init_repo(&repo, "main");
            commit_file(&repo, "tracked.txt", "base\n", "initial");
            let blob = git_text(&repo, &["hash-object", "tracked.txt"]);
            let object = repo.join(".git/objects").join(&blob[..2]).join(&blob[2..]);
            run_git(&repo, &["config", "core.repositoryformatversion", "1"]);
            run_git(&repo, &["config", "extensions.partialClone", "origin"]);
            run_git(&repo, &["config", "remote.origin.promisor", "true"]);
            run_git(
                &repo,
                &["config", "remote.origin.url", "agenturmprobe::unused"],
            );
            run_git(&repo, &["config", "protocol.agenturmprobe.allow", "always"]);
            fs::remove_file(object).unwrap();
            fs::write(
                repo.join("tracked.txt"),
                "changed without the original object\n",
            )
            .unwrap();

            let bin = fixture.0.join("transport-bin");
            fs::create_dir(&bin).unwrap();
            let marker = fixture.0.join("transport-executed");
            write_script(
                &bin.join("git-remote-agenturmprobe"),
                &format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
            );
            let tree_before = tree_state(&repo);
            let error = super::capture(&repo, true)
                .err()
                .expect("missing promisor object must fail explicitly");
            assert!(error.contains("Git") || error.contains("object"), "{error}");
            assert!(!marker.exists());
            assert_eq!(tree_state(&repo), tree_before);
        }

        #[test]
        fn malformed_oversized_and_timed_out_git_output_is_bounded() {
            let fixture = Scratch::new("sha1", None).unwrap();
            let repo = fixture.0.join("repo");
            init_repo(&repo, "main");
            commit_file(&repo, "tracked.txt", "base\n", "initial");
            let bin = fixture.0.join("bin");
            fs::create_dir(&bin).unwrap();
            let fake = bin.join("git");

            write_script(&fake, "#!/bin/sh\nprintf 'unexpected output\\n'\n");
            let error = capture_with_binary(
                &GitBinary::at(fake.clone()),
                &repo,
                false,
                Duration::from_secs(2),
            )
            .err()
            .expect("malformed output must fail");
            assert!(error.contains("unexpected paths"), "{error}");

            write_script(
                &fake,
                "#!/bin/sh\nprintf '/nonexistent-agenturm-root\\n/index\\n/objects\\nsha1\\n'\n",
            );
            let error = capture_with_binary(
                &GitBinary::at(fake.clone()),
                &repo,
                false,
                Duration::from_secs(2),
            )
            .err()
            .expect("malformed output must fail");
            assert!(error.contains("worktree root"), "{error}");

            write_script(
                &fake,
                "#!/bin/sh\ndd if=/dev/zero bs=4096 count=200 2>/dev/null\n",
            );
            let error = capture_with_binary(
                &GitBinary::at(fake.clone()),
                &repo,
                false,
                Duration::from_secs(3),
            )
            .err()
            .expect("oversized output must fail");
            assert!(error.contains("output limit"), "{error}");

            write_script(&fake, "#!/bin/sh\nexec sleep 30\n");
            let started = Instant::now();
            let error = capture_with_binary(
                &GitBinary::at(fake),
                &repo,
                false,
                Duration::from_millis(150),
            )
            .err()
            .expect("timeout must fail");
            assert!(error.contains("timed out"), "{error}");
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "timeout took {:?}",
                started.elapsed()
            );
        }
    }
}
