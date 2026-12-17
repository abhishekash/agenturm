"""Private work-directory reservation and bounded child I/O for the fixtures."""

from contextlib import contextmanager, ExitStack
import os
from pathlib import Path
import pwd
import select
import signal
import stat
import subprocess
import threading
import time

DIRECTORY = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
LOG_BYTES = 64 * 1024
READY_BYTES = 256


def directory_candidate(path):
    path = path.absolute()
    if ".." in path.parts or path != path.resolve():
        raise ValueError("--work-dir must use a canonical path without symlinks or '..'")
    if any(part.is_symlink() for part in (path, *path.parents)):
        raise ValueError("--work-dir must not contain a symlink")
    homes = {Path.home().resolve(), Path(pwd.getpwuid(os.getuid()).pw_dir).resolve()}
    if any(path == home or path in home.parents or home in path.parents for home in homes):
        raise ValueError("--work-dir must be outside the operator HOME")
    if not path.parent.is_dir():
        raise ValueError("--work-dir's parent directory must exist")
    try:
        info = path.lstat()
    except FileNotFoundError:
        return path, None
    if not stat.S_ISDIR(info.st_mode):
        raise ValueError("--work-dir must be an empty directory")
    return path, info


@contextmanager
def reserve_root(path, previous):
    with ExitStack() as stack:
        parent = os.open(path.parent, DIRECTORY)
        stack.callback(os.close, parent)
        if previous is None:
            os.mkdir(path.name, mode=0o700, dir_fd=parent)
        fd = os.open(path.name, DIRECTORY, dir_fd=parent)
        stack.callback(os.close, fd)
        area = WorkArea(path, fd)
        if previous is not None and not os.path.samestat(previous, area.identity):
            raise ValueError("fixture work directory changed during reservation")
        area.check()
        with os.scandir(fd) as entries:
            if next(entries, None) is not None:
                raise ValueError("--work-dir must be empty")
        if area.identity.st_uid != os.getuid() or area.identity.st_mode & 0o022:
            raise ValueError("--work-dir must be owned by this user and not writable by others")
        os.fchmod(fd, 0o700)
        with area.create_file("history.sqlite") as db:
            area.db_identity = os.fstat(db.fileno())
        yield area
        area.check()


class WorkArea:
    def __init__(self, path, fd):
        self.path = path
        self.fd = fd
        self.identity = os.fstat(fd)
        self.db = path / "history.sqlite"
        self.db_identity = None

    def check(self):
        try:
            current = self.path.lstat()
            if self.path != self.path.resolve() or not os.path.samestat(current, self.identity):
                raise ValueError("fixture work directory was replaced")
            if self.db_identity is not None and not os.path.samestat(self.db.lstat(), self.db_identity):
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


def kill_group(process):
    try:
        os.killpg(process.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass


@contextmanager
def managed(command, *, area, env, log, stdin=subprocess.DEVNULL, ready_timeout=None):
    # All commands receive named paths so recheck the pinned root and reserved
    # database immediately before handing those paths to a child.
    area.check()
    process = subprocess.Popen(
        command, cwd=area.path / "home", env=env, stdin=stdin,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True, umask=0o077,
    )
    readers = []

    def drain(stream):
        reader = threading.Thread(target=log.drain, args=(stream,), daemon=True)
        reader.start()
        readers.append(reader)

    try:
        drain(process.stderr)
        ready = None if ready_timeout is None else readiness_line(process.stdout, log, ready_timeout)
        drain(process.stdout)
        yield process, ready
    finally:
        try:
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            kill_group(process)
            process.wait(timeout=5)
        finally:
            for reader in readers:
                reader.join(timeout=2)
            if any(reader.is_alive() for reader in readers):
                kill_group(process)
                for reader in readers:
                    reader.join(timeout=2)
            process.stdout.close()
            process.stderr.close()
    area.check()
    if process.returncode:
        raise ValueError(f"{command[1]} exited {process.returncode}; see the bounded fixture log")
