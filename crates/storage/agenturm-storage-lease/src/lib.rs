//! Cooperative database writer lease for Linux and macOS.
//!
//! The standalone Rust Store takes this lease for writable filesystem
//! connections. A lease checks its identity state at acquire and at each
//! explicit [`WriterLease::verify_admission`] call. It cannot fence an already
//! in-flight write, an old process that stopped cooperating, or a process that
//! deliberately ignores the advisory lock or writes SQLite directly.
//!
//! # Cooperative limits
//!
//! * The lease is an advisory lock file beside the database, not a SQLite
//!   transaction lock. A writable connection must acquire and retain one
//!   lease for its full lifetime, from before schema initialization or
//!   migration until the connection closes, and must recheck
//!   [`WriterLease::verify_admission`] immediately before every write,
//!   transaction, or other admission boundary.
//! * [`WriterLease::verify_admission`] is a check-then-act guard. It does not
//!   make a later write atomic with the identity check. A process that
//!   replaces the database or lock path after the check can still affect a
//!   later SQLite call; SQLite's own locking still serializes live
//!   connections, and readers remain usable alongside one writer.
//! * The lock relies on local filesystem advisory locking. Network mounts may
//!   emulate or disable those locks; the guarantee is limited to cooperating
//!   Agenturm writers using the same local database path.
//! * A stale lock file left by a crash is harmless: the kernel releases the
//!   advisory lock when the owning process exits or closes its final
//!   descriptor. The next owner reuses the same regular lock file, which
//!   carries no PID or JSON state, after validating its identity and current
//!   owner.
//!
//! # Reusable identity contract (for D-020 and D-024)
//!
//! Any later collector, service, or host-metrics writer that opens the local
//! history writable must use this crate (directly, or through
//! `Store::open`/`Store::open_collector`) and keep the returned lease alive
//! for the writer's lifetime. The identity contract is:
//!
//! * The database path must be absolute and resolve to a singly linked
//!   regular file (`nlink == 1`). A final symlink is allowed, but the lexical
//!   path identity and its canonical target path are both bound at acquire.
//! * Physical identity is the open file's `(st_dev, st_ino)` pair, captured
//!   from metadata. It is never inferred from a path spelling, basename, or
//!   contents. The canonical target path is also rechecked so rename,
//!   replacement, symlink retargeting, or a new hardlink invalidates
//!   admission. Existing histories need no conversion; only a private
//!   sibling lock file is added.
//! * The private sibling lock file is named
//!   `.<database-basename>.agenturm-writer.lock` beside the canonical target.
//!   It is opened without following a final symlink, with close-on-exec and
//!   nonblocking flags, and must remain a singly linked regular file owned by
//!   the current effective UID (`geteuid`) with mode `0600`. Ownership is
//!   compared with the current process identity on every check rather than
//!   trusting a stale PID or file contents.
//! * The lock itself is a nonblocking OS `flock(2)` exclusive lock on the
//!   retained lock descriptor. Same-process clones (including different
//!   symlink aliases that resolve to the same target and lock file) share one
//!   descriptor and release it only when the final handle drops. An
//!   independent open descriptor or process gets [`std::io::ErrorKind::WouldBlock`].
//!   Unsafe path, replacement, or ownership states get
//!   [`std::io::ErrorKind::PermissionDenied`]. A lease handle copied across
//!   `fork(2)` is rejected by the retained PID guard rather than reused.
//! * Do not delete, rewrite, or use the lock file as an ownership marker.
//!   Reacquire after replacement/rename to bind the new device/inode pair.
//!
//! # Linux and Darwin behavior
//!
//! Linux and Darwin both expose `flock(2)` locks attached to the open file
//! description, so closing one duplicate descriptor does not release the lock
//! and the kernel releases it automatically on abrupt process exit. This is
//! deliberately unlike POSIX `fcntl(2)` record locks, where closing any
//! descriptor for the file drops process locks. Rust's `File::try_lock` uses
//! the same OS primitive; this crate calls `flock(2)` directly to map
//! contention to a clear stable error.
//!
//! Darwin differences are in filesystem and API surface, not the identity
//! model: APFS/HFS+ are usually case-insensitive, so path spelling must never
//! be treated as identity; the lease compares device/inode identity and the
//! lock descriptor instead. `O_NOFOLLOW`, `O_CLOEXEC`, `O_NONBLOCK`,
//! `st_dev`/`st_ino`/`st_uid`/`st_nlink`, and `geteuid` behave equivalently for
//! this check. Darwin lacks Linux-specific `renameat2`-style flags, which is
//! outside this lease; neither platform provides cross-host exclusion over
//! network filesystems. Native macOS execution is required to qualify runtime
//! behavior on an Apple Silicon filesystem.

#![forbid(unsafe_op_in_unsafe_fn)]

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unix {
    use std::ffi::OsString;
    use std::fs::{self, File, Metadata, OpenOptions};
    use std::io::{self, ErrorKind};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex, OnceLock, Weak};

    fn denied(reason: &'static str) -> io::Error {
        io::Error::new(ErrorKind::PermissionDenied, reason)
    }

    fn contended() -> io::Error {
        io::Error::new(
            ErrorKind::WouldBlock,
            "writer lease is already held by another process",
        )
    }

    fn identity(metadata: &Metadata) -> (u64, u64) {
        (metadata.dev(), metadata.ino())
    }

    fn current_uid() -> u32 {
        // SAFETY: geteuid has no arguments, pointers, or caller preconditions.
        unsafe { libc::geteuid() }
    }

    fn lock_exclusive_nonblocking(file: &File) -> io::Result<()> {
        loop {
            // SAFETY: flock operates on the valid open descriptor owned by
            // `file`; it takes no pointers or ownership of process memory.
            let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if result == 0 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if error.kind() == ErrorKind::Interrupted {
                continue;
            }
            if error.kind() == ErrorKind::WouldBlock {
                return Err(contended());
            }
            return Err(error);
        }
    }

    struct LexicalBinding {
        path: PathBuf,
        path_identity: (u64, u64),
        target: PathBuf,
        target_identity: (u64, u64),
    }

    impl LexicalBinding {
        fn capture(path: &Path) -> io::Result<Self> {
            if !path.is_absolute() {
                return Err(denied("writer lease requires an absolute database path"));
            }
            let path_identity = identity(&fs::symlink_metadata(path)?);
            let target = fs::canonicalize(path)?;
            let target_metadata = fs::symlink_metadata(&target)?;
            if !target_metadata.is_file() || target_metadata.nlink() != 1 {
                return Err(denied(
                    "writer lease target is not singly linked regular file",
                ));
            }
            let binding = Self {
                path: path.to_path_buf(),
                path_identity,
                target,
                target_identity: identity(&target_metadata),
            };
            binding.verify()?;
            Ok(binding)
        }

        fn verify(&self) -> io::Result<()> {
            if identity(&fs::symlink_metadata(&self.path)?) != self.path_identity
                || fs::canonicalize(&self.path)? != self.target
            {
                return Err(denied("writer lease database path changed"));
            }
            let reached = fs::metadata(&self.path)?;
            let target = fs::symlink_metadata(&self.target)?;
            if !reached.is_file()
                || !target.is_file()
                || reached.nlink() != 1
                || target.nlink() != 1
                || identity(&reached) != self.target_identity
                || identity(&target) != self.target_identity
            {
                return Err(denied("writer lease database target changed"));
            }
            Ok(())
        }
    }

    fn lock_path(target: &Path) -> io::Result<PathBuf> {
        let parent = target
            .parent()
            .ok_or_else(|| denied("writer lease target has no parent"))?;
        let basename = target
            .file_name()
            .ok_or_else(|| denied("writer lease target has no filename"))?;
        let mut filename = OsString::from(".");
        filename.push(basename);
        filename.push(".agenturm-writer.lock");
        Ok(parent.join(filename))
    }

    struct Inner {
        file: File,
        lock_path: PathBuf,
        lock_identity: (u64, u64),
        target: PathBuf,
        target_identity: (u64, u64),
        pid: u32,
    }

    impl Inner {
        fn verify(&self) -> io::Result<()> {
            if self.pid != std::process::id() {
                return Err(denied("writer lease cannot be reused after fork"));
            }
            let opened = self.file.metadata()?;
            let named = fs::symlink_metadata(&self.lock_path)?;
            let owner = current_uid();
            if !opened.is_file()
                || !named.is_file()
                || identity(&opened) != self.lock_identity
                || identity(&named) != self.lock_identity
                || opened.nlink() != 1
                || named.nlink() != 1
                || opened.uid() != owner
                || named.uid() != owner
                || opened.mode() & 0o7777 != 0o600
                || named.mode() & 0o7777 != 0o600
            {
                return Err(denied("writer lease lock file changed"));
            }
            let target = fs::symlink_metadata(&self.target)?;
            if !target.is_file() || target.nlink() != 1 || identity(&target) != self.target_identity
            {
                return Err(denied("writer lease database target changed"));
            }
            Ok(())
        }
    }

    struct Registry {
        pid: u32,
        entries: Vec<Weak<Inner>>,
    }

    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();

    fn registry() -> &'static Mutex<Registry> {
        REGISTRY.get_or_init(|| {
            Mutex::new(Registry {
                pid: std::process::id(),
                entries: Vec::new(),
            })
        })
    }

    /// A checked advisory lease on an existing file. Clones share one lock FD.
    /// Dropping the final clone closes the FD and releases the OS lock.
    pub struct WriterLease {
        inner: Arc<Inner>,
        lexical: LexicalBinding,
    }

    impl WriterLease {
        /// Acquire the private sibling lock for an existing absolute path.
        /// Final symlinks are allowed, but the target and lexical link are bound.
        pub fn acquire(path: impl AsRef<Path>) -> io::Result<Self> {
            let lexical = LexicalBinding::capture(path.as_ref())?;
            let lock_path = lock_path(&lexical.target)?;
            let pid = std::process::id();
            let mut registry = registry()
                .lock()
                .map_err(|_| denied("writer lease registry poisoned"))?;
            if registry.pid != pid {
                registry.entries.clear();
                registry.pid = pid;
            }
            registry.entries.retain(|value| value.strong_count() > 0);
            let named_lock_identity = match fs::symlink_metadata(&lock_path) {
                Ok(metadata) if metadata.is_file() => Some(identity(&metadata)),
                Ok(_) => None,
                Err(error) if error.kind() == ErrorKind::NotFound => None,
                Err(error) => return Err(error),
            };
            for entry in &registry.entries {
                let Some(inner) = entry.upgrade() else {
                    continue;
                };
                let same_lock_path = inner.lock_path == lock_path;
                let same_lock_inode = named_lock_identity == Some(inner.lock_identity);
                if !same_lock_path && !same_lock_inode {
                    continue;
                }
                if inner.target_identity != lexical.target_identity {
                    return Err(denied("writer lease target differs from active owner"));
                }
                inner.verify()?;
                lexical.verify()?;
                return Ok(Self { inner, lexical });
            }
            // An existing FIFO/device could block or have side effects on
            // open. The nofollow and nonblocking flags still cover a change
            // between this check and open; fstat closes the remaining race.
            match fs::symlink_metadata(&lock_path) {
                Ok(metadata) if !metadata.is_file() => {
                    return Err(denied("writer lease lock path is not a regular file"));
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error),
                Ok(_) => {}
            }
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
                .open(&lock_path)?;
            let lock_identity = identity(&file.metadata()?);
            let inner = Arc::new(Inner {
                file,
                lock_path: lock_path.clone(),
                lock_identity,
                target: lexical.target.clone(),
                target_identity: lexical.target_identity,
                pid,
            });
            inner.verify()?;
            lock_exclusive_nonblocking(&inner.file)?;
            inner.verify()?;
            lexical.verify()?;
            registry.entries.push(Arc::downgrade(&inner));
            Ok(Self { inner, lexical })
        }

        /// Call immediately before a prospective write. The check is not an
        /// atomic fence across the later transaction or an old process.
        pub fn verify_admission(&self) -> io::Result<()> {
            self.inner.verify()?;
            self.lexical.verify()
        }

        /// The canonical database target captured at lease acquisition.
        /// Recheck admission around any open using this pathname.
        pub fn database_path(&self) -> &Path {
            &self.inner.target
        }

        /// The resolved sibling lock path, for diagnostics and tests only.
        pub fn lock_path(&self) -> &Path {
            &self.inner.lock_path
        }
    }

    impl Clone for WriterLease {
        fn clone(&self) -> Self {
            Self {
                inner: Arc::clone(&self.inner),
                lexical: LexicalBinding {
                    path: self.lexical.path.clone(),
                    path_identity: self.lexical.path_identity,
                    target: self.lexical.target.clone(),
                    target_identity: self.lexical.target_identity,
                },
            }
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use unix::WriterLease;

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub struct WriterLease;

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
impl WriterLease {
    pub fn acquire(_path: impl AsRef<std::path::Path>) -> std::io::Result<Self> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "writer lease is supported on Linux and macOS",
        ))
    }

    pub fn verify_admission(&self) -> std::io::Result<()> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "writer lease is supported on Linux and macOS",
        ))
    }
}
