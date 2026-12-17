"""Private work-directory reservation and bounded child I/O for the fixtures."""

from contextlib import contextmanager, ExitStack
import os
from pathlib import Path
import pwd
import select
import signal
import stat
import subprocess
import sys
import threading
import time

DIRECTORY = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
LOG_BYTES = 64 * 1024
READY_BYTES = 256


def system_temp_path(path):
    # Darwin's system aliases are fixed entries under the root-owned `/`.
    # Translate only these stock aliases, then walk the physical path without
    # following any links (including links beneath /private/var/folders).
    if sys.platform == "darwin" and len(path.parts) > 1 and path.parts[1] in ("tmp", "var"):
        alias = Path("/") / path.parts[1]
        if alias.is_symlink():
            target = f"private/{alias.name}"
            if alias.lstat().st_uid != 0 or os.readlink(alias) not in (target, f"/{target}"):
                raise ValueError("untrusted Darwin system temporary directory symlink")
            return Path("/private", *path.parts[1:])
    return path


def directory_id(info):
    return info.st_dev, info.st_ino


def trusted_directory(info):
    # Other users can add entries to a sticky system temp directory, but
    # cannot replace an existing entry whose owner is trusted by this walk.
    return (info.st_uid in (0, os.getuid()) and
            (not info.st_mode & 0o022 or bool(info.st_mode & stat.S_ISVTX)))


@contextmanager
def walk_ancestors(path):
    with ExitStack() as stack:
        parent = None
        identities = []
        current = Path("/")
        for component in path.parts:
            current /= component
            try:
                fd = os.open(component, DIRECTORY, dir_fd=parent)
            except OSError:
                entry = os.stat(component, dir_fd=parent, follow_symlinks=False)
                if stat.S_ISLNK(entry.st_mode):
                    raise ValueError(f"--work-dir must not contain a symlink: {current}") from None
                raise
            stack.callback(os.close, fd)
            info = os.fstat(fd)
            if not trusted_directory(info):
                raise ValueError(f"untrusted work-directory ancestor: {current}")
            identities.append(directory_id(info))
            parent = fd
        yield parent, tuple(identities)


def existing_directory(parent, name):
    try:
        info = os.stat(name, dir_fd=parent, follow_symlinks=False)
    except FileNotFoundError:
        return None
    if stat.S_ISLNK(info.st_mode):
        raise ValueError("--work-dir must not contain a symlink")
    if not stat.S_ISDIR(info.st_mode):
        raise ValueError("--work-dir must be an empty directory")
    return info


def reject_home(ancestry, candidate):
    homes = {Path.home().resolve(), Path(pwd.getpwuid(os.getuid()).pw_dir).resolve()}
    candidate_id = directory_id(candidate) if candidate is not None else None
    for home in homes:
        try:
            home_id = directory_id(home.stat())
        except FileNotFoundError:
            continue
        if home_id in ancestry or candidate_id == home_id:
            raise ValueError("--work-dir must be outside the operator HOME")
        if candidate_id is not None and any(
            candidate_id == directory_id(parent.stat()) for parent in home.parents
        ):
            raise ValueError("--work-dir must be outside the operator HOME")


def directory_candidate(path):
    path = path.absolute()
    if ".." in path.parts:
        raise ValueError("--work-dir must not contain '..'")
    path = system_temp_path(Path("/", *path.parts[1:]))
    if path == Path("/"):
        raise ValueError("--work-dir must be outside the operator HOME")
    with walk_ancestors(path.parent) as (parent, ancestry):
        info = existing_directory(parent, path.name)
        reject_home(ancestry, info)
        return path, info


@contextmanager
def reserve_root(path, previous, *, termination=None):
    with walk_ancestors(path.parent) as (parent, ancestry):
        reject_home(ancestry, existing_directory(parent, path.name))
        if previous is None:
            os.mkdir(path.name, mode=0o700, dir_fd=parent)
        fd = os.open(path.name, DIRECTORY, dir_fd=parent)
        try:
            area = WorkArea(path, fd, ancestry, termination)
            if previous is not None and not os.path.samestat(previous, area.identity):
                raise ValueError("fixture work directory changed during reservation")
            with os.scandir(fd) as entries:
                if next(entries, None) is not None:
                    raise ValueError("--work-dir must be empty")
            if area.identity.st_uid != os.getuid() or area.identity.st_mode & 0o022:
                raise ValueError("--work-dir must be owned by this user and not writable by others")
            area.check()
            os.fchmod(fd, 0o700)
            with area.create_file("history.sqlite") as db:
                area.db_identity = os.fstat(db.fileno())
            yield area
            area.check()
        finally:
            os.close(fd)


class WorkArea:
    def __init__(self, path, fd, ancestry, termination):
        self.path = path
        self.fd = fd
        self.identity = os.fstat(fd)
        self.ancestry = ancestry
        self.termination = termination or Termination()
        self.db = path / "history.sqlite"
        self.db_identity = None

    def check(self):
        try:
            with walk_ancestors(self.path) as (current, ancestry):
                if ancestry != (*self.ancestry, directory_id(self.identity)):
                    raise ValueError("fixture work directory was replaced")
                if os.fstat(current).st_mode & 0o022:
                    raise ValueError("fixture work directory became writable by others")
                if self.db_identity is not None:
                    info = os.stat(self.db.name, dir_fd=current, follow_symlinks=False)
                    if not os.path.samestat(info, self.db_identity):
                        raise ValueError("fixture database path was replaced")
        except FileNotFoundError as error:
            raise ValueError("fixture work directory or database path was removed") from error

    def create_file(self, name):
        fd = os.open(name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600,
                     dir_fd=self.fd)
        return os.fdopen(fd, "wb")

    def environment(self):
        for subdir in ("home", "tmp", "config", "cache", "data", "state", "runtime", "empty-path"):
            os.mkdir(subdir, mode=0o700, dir_fd=self.fd)
        root = self.path
        return {
            "HOME": str(root / "home"), "PATH": str(root / "empty-path"),
            "TMPDIR": str(root / "tmp"), "XDG_CONFIG_HOME": str(root / "config"),
            "XDG_STATE_HOME": str(root / "state"), "XDG_CACHE_HOME": str(root / "cache"),
            "XDG_DATA_HOME": str(root / "data"), "XDG_RUNTIME_DIR": str(root / "runtime"),
            "LANG": "C", "TZ": "UTC",
        }


class BoundedLog:
    def __init__(self, stream, limit=LOG_BYTES):
        self.stream = stream
        self.remaining = limit
        self.lock = threading.Lock()

    def write(self, data):
        with self.lock:
            keep = data[:self.remaining]
            self.stream.write(keep)
            self.remaining -= len(keep)

    def drain(self, stream):
        while chunk := os.read(stream.fileno(), 8192):
            self.write(chunk)


def readiness_line(stream, log, timeout):
    deadline = time.monotonic() + timeout
    line = bytearray()
    while len(line) < READY_BYTES:
        remaining = deadline - time.monotonic()
        if remaining <= 0 or not select.select([stream], [], [], remaining)[0]:
            raise ValueError("fixture receiver readiness timed out")
        chunk = os.read(stream.fileno(), READY_BYTES - len(line))
        if not chunk:
            raise ValueError("fixture receiver exited before completing its readiness line")
        log.write(chunk)
        line.extend(chunk)
        if b"\n" in line:
            return bytes(line.partition(b"\n")[0]) + b"\n"
    raise ValueError("fixture receiver readiness line exceeds size limit")


class TerminationRequested(Exception):
    def __init__(self, signum):
        self.signum = signum
        super().__init__(signal.Signals(signum).name)


class Termination:
    def __init__(self):
        self.requested = None
        self.deferred = False

    @contextmanager
    def handle_signals(self):
        previous = {}
        try:
            for signum in (signal.SIGTERM, signal.SIGINT):
                previous[signum] = signal.signal(signum, self.request)
            yield
            self.check()
        finally:
            for signum, handler in previous.items():
                signal.signal(signum, handler)

    def request(self, signum, _frame):
        if self.requested is None:
            self.requested = signum
            if not self.deferred:
                self.check()

    def check(self):
        if self.requested is not None:
            raise TerminationRequested(self.requested)

    @contextmanager
    def defer(self):
        # Do not interrupt Popen before its child is owned, or interrupt its
        # cleanup. The child itself never inherits a blocked SIGTERM mask.
        self.deferred = True
        try:
            yield
        finally:
            self.deferred = False


def signal_group(process, signum):
    try:
        os.killpg(process.pid, signum)
    except ProcessLookupError:
        pass


def finish_child(process, readers, termination):
    cancelled = termination.requested is not None
    try:
        if cancelled:
            signal_group(process, signal.SIGTERM)
        elif process.poll() is None:
            process.terminate()
        # Give the real collector time to reap its separately grouped plugin
        # hosts before escalating against the managed child group.
        process.wait(timeout=5 if cancelled else 10)
    except subprocess.TimeoutExpired:
        signal_group(process, signal.SIGKILL)
        process.wait(timeout=5)
    finally:
        if termination.requested is not None:
            # A descendant may have closed its pipes and outlived its leader.
            signal_group(process, signal.SIGKILL)
        for reader in readers:
            reader.join(timeout=2)
        if any(reader.is_alive() for reader in readers):
            signal_group(process, signal.SIGKILL)
            for reader in readers:
                reader.join(timeout=2)
        process.stdout.close()
        process.stderr.close()


@contextmanager
def managed(command, *, area, env, log, stdin=subprocess.DEVNULL, ready_timeout=None):
    # All commands receive named paths so recheck the pinned root and reserved
    # database immediately before handing those paths to a child.
    area.check()
    process = None
    readers = []

    def drain(stream):
        with area.termination.defer():
            reader = threading.Thread(target=log.drain, args=(stream,), daemon=True)
            reader.start()
            readers.append(reader)
        area.termination.check()

    try:
        with area.termination.defer():
            area.termination.check()
            process = subprocess.Popen(
                command, cwd=area.path / "home", env=env, stdin=stdin,
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True, umask=0o077,
            )
        area.termination.check()
        drain(process.stderr)
        ready = None if ready_timeout is None else readiness_line(process.stdout, log, ready_timeout)
        drain(process.stdout)
        yield process, ready
    finally:
        with area.termination.defer():
            if process is not None:
                finish_child(process, readers, area.termination)
    area.termination.check()
    area.check()
    if process.returncode:
        raise ValueError(f"{command[1]} exited {process.returncode}; see the bounded fixture log")
