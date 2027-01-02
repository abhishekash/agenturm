"""JSON-lines control for an actual cockpit on a controlling PTY (requires pyte)."""

import codecs
import errno
import fcntl
import json
import os
from pathlib import Path
import pty
import select
import signal
import struct
import sys
import termios
import time

import pyte


TIMEOUT = 10


def set_size(fd, width, height):
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", height, width, 0, 0))


def reply(**value):
    print(json.dumps(value), flush=True)


def main(binary, home, width, height, archive=None, *, monochrome=False, evidence_inbox=False):
    home = Path(home).resolve()
    # Do not inherit a live user's config, source settings, or multiplexer socket.
    env = {"PATH": os.defpath, "TERM": "xterm-256color", "LANG": "C.UTF-8", "HOME": str(home)}
    if monochrome:
        env["NO_COLOR"] = "1"
    if evidence_inbox:
        env["AGENTURM_EVIDENCE_INBOX"] = "1"
    if os.environ.get("AGENTURM_CLASSIC_HOME") in {"1", "true", "TRUE", "yes"}:
        env["AGENTURM_CLASSIC_HOME"] = os.environ["AGENTURM_CLASSIC_HOME"]
    for opt_in in ("AGENTURM_DECISION_HOME",):
        if os.environ.get(opt_in) in {"1", "true", "TRUE", "yes"}:
            env[opt_in] = os.environ[opt_in]
    for name, path in {
        "XDG_CONFIG_HOME": home / ".config",
        "XDG_STATE_HOME": home / ".local/state",
        "XDG_DATA_HOME": home / ".local/share",
        "XDG_CACHE_HOME": home / ".cache",
        "XDG_RUNTIME_DIR": home / "runtime",
        "TMPDIR": home / "tmp",
    }.items():
        path.mkdir(parents=True, exist_ok=True, mode=0o700)
        env[name] = str(path)
    args = [binary] if archive is None else [binary, "cockpit", "--db", archive]
    width, height = int(width), int(height)
    # Synchronize initial size with exec, so the first draw sees the correct size.
    gate_read, gate_write = os.pipe()
    pid, fd = pty.fork()
    if pid == 0:
        try:
            os.close(gate_write)
            if os.read(gate_read, 1) != b"1":
                os._exit(1)
            os.close(gate_read)
            os.chdir(home)
            os.execve(binary, args, env)
        except BaseException as exc:
            print(f"cockpit exec: {exc}", file=sys.stderr, flush=True)
            os._exit(127)

    os.close(gate_read)
    screen = pyte.Screen(width, height)
    stream = pyte.Stream(screen)
    utf8 = codecs.getincrementaldecoder("utf-8")(errors="replace")
    transcript = b""
    reaped = False

    def visible():
        # pyte can leave an empty stub cell behind when a wide character is
        # overwritten by a diff update. Its display property indexes char[0]
        # and crashes on that orphan stub; blank cells render as spaces.
        for row in screen.buffer.values():
            for x in range(screen.columns):
                if row[x].data == "":
                    row[x] = row[x]._replace(data=" ")
        return "\n".join(row.rstrip() for row in screen.display)

    def pump(timeout):
        nonlocal transcript
        if not select.select([fd], [], [], timeout)[0]:
            return False
        try:
            chunk = os.read(fd, 65536)
        except OSError as exc:
            if exc.errno != errno.EIO:
                raise
            chunk = b""
        if not chunk:
            raise EOFError("cockpit closed its PTY")
        transcript = (transcript + chunk)[-2048:]
        stream.feed(utf8.decode(chunk))
        return True

    try:
        try:
            set_size(fd, width, height)
            os.write(gate_write, b"1")
        finally:
            os.close(gate_write)
        reply(ok=None)
        for line in sys.stdin:
            command = json.loads(line)
            op = command["op"]
            if op == "key":
                pending = command["key"].encode("utf-8")
                while pending:
                    if not select.select([], [fd], [], TIMEOUT)[1]:
                        raise TimeoutError("writing cockpit input")
                    pending = pending[os.write(fd, pending):]
                reply(ok=None)
            elif op == "resize":
                width, height = command["width"], command["height"]
                # Apply all available old-size diffs before changing decoder geometry.
                while pump(0):
                    pass
                screen.resize(lines=height, columns=width)
                set_size(fd, width, height)
                reply(ok=None)
            elif op == "wait-exit":
                deadline = time.monotonic() + TIMEOUT
                try:
                    while time.monotonic() < deadline:
                        pump(max(0, deadline - time.monotonic()))
                except EOFError:
                    while time.monotonic() < deadline:
                        child, status = os.waitpid(pid, os.WNOHANG)
                        if child == pid:
                            reaped = True
                            if os.waitstatus_to_exitcode(status) != 0:
                                raise RuntimeError(f"cockpit exited with status {status}")
                            if b"\x1b[?1049l" not in transcript or b"\x1b[?25h" not in transcript:
                                raise RuntimeError("cockpit did not restore the alternate screen and cursor")
                            reply(ok=None)
                            break
                        time.sleep(0.01)
                if not reaped:
                    raise TimeoutError("cockpit did not exit")
                break
            elif op == "wait":
                deadline = time.monotonic() + command.get("timeout", TIMEOUT)
                soft = bool(command.get("soft", False))
                while True:
                    remaining = deadline - time.monotonic()
                    if remaining <= 0:
                        if soft:
                            reply(ok={"matched": False})
                            break
                        raise TimeoutError("expected screen did not appear")
                    # Drain the diff *before* asking pyte to decode the cells. Mid-redraw,
                    # a double-width continuation without its lead cell can break display.
                    if pump(min(0.04, remaining)):
                        continue
                    text = visible()
                    underline = command.get("underlined")
                    active = (underline is None or any(
                        underline in "".join(row[x].data if row[x].underscore else " "
                                             for x in range(screen.columns))
                        for row in screen.buffer.values()
                    ))
                    if (active and all(s in text for s in command["present"])
                            and not any(s in text for s in command["absent"])):
                        if monochrome and any(
                                cell.fg != "default" or cell.bg != "default"
                                for row in screen.buffer.values() for cell in row.values()):
                            raise ValueError("NO_COLOR cockpit painted a color")
                        reply(ok={"matched": True, "text": text} if soft else text)
                        break
            else:
                raise ValueError(f"unknown operation: {op}")
    except Exception as exc:
        try:
            cells = visible()
        except IndexError:
            cells = "[incomplete wide-character cell]"
        reply(error=f"{exc}\n--- terminal cells ---\n{cells}\n--- PTY tail ---\n{transcript!r}")
    finally:
        # The cockpit owns its PTY session/process group. Never leave it running
        # when the Rust test drops the driver (including after an assertion).
        if not reaped:
            try:
                os.killpg(pid, signal.SIGKILL)
            except ProcessLookupError:
                # forkpty's child may not have called setsid yet after a startup error.
                try:
                    os.kill(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            os.waitpid(pid, 0)
        os.close(fd)


if __name__ == "__main__":
    main(*(arg for arg in sys.argv[1:] if arg not in ("--monochrome", "--evidence-inbox")),
         monochrome="--monochrome" in sys.argv[1:],
         evidence_inbox="--evidence-inbox" in sys.argv[1:])
