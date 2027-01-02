#!/usr/bin/env python3
"""Drive the packaged Agenturm cockpit on a controlling PTY for D-014.

This helper is invoked by scripts/verify-rust-macos-candidate.sh on an Apple
Silicon Mac. It uses only the Python standard library and only the isolated
synthetic HOME and database prepared by that verifier. The cockpit process is
started with an explicit minimal environment (HOME, empty PATH directory,
TMPDIR, LANG, TERM and an optional TZ) so no developer toolchain or inherited
configuration is available to the packaged executable. The default decision
default is verified by the classic Agents tests, while the opt-in decision Home
gets a smoke check with AGENTURM_DECISION_HOME=1.
"""

import argparse
import codecs
import errno
import fcntl
import json
import os
from pathlib import Path
import pty
import select
import shutil
import signal
import struct
import sys
import termios
import time


TIMEOUT_KEY = 5.0


class Screen:
    def __init__(self, width, height):
        self.width = max(1, width)
        self.height = max(1, height)
        self.cells = [[" "] * self.width for _ in range(self.height)]
        self.row = 0
        self.col = 0

    def clear(self):
        for line in self.cells:
            line[:] = [" "] * self.width

    def clear_row(self, row, start, end):
        if row >= self.height:
            return
        start = min(start, self.width)
        end = min(end, self.width)
        for index in range(max(0, start), max(0, end)):
            self.cells[row][index] = " "

    def scroll_up(self):
        self.cells.pop(0)
        self.cells.append([" "] * self.width)
        self.row = self.height - 1

    def put(self, character):
        if self.col >= self.width:
            self.col = 0
            self.row += 1
            if self.row >= self.height:
                self.scroll_up()
        self.cells[self.row][self.col] = character
        if self.col < self.width:
            self.col += 1

    def text(self):
        return "\n".join("".join(line).rstrip() for line in self.cells)


class Parser:
    def __init__(self, width, height):
        self.screen = Screen(width, height)
        self.mode = "ground"
        self.params = []
        self.pending = ""

    def apply_csi(self, params, final):
        text = "".join(params)
        private = text.startswith(("?", ">", "!"))
        numbers = []
        for part in text.lstrip("?>!").replace(":", ";").split(";"):
            try:
                numbers.append(int(part))
            except ValueError:
                numbers.append(0)
        count = numbers[0] if numbers and numbers[0] > 0 else 1
        screen = self.screen
        if final in ("H", "f"):
            row = (numbers[0] if numbers and numbers[0] > 0 else 1) - 1
            col = (numbers[1] if len(numbers) > 1 and numbers[1] > 0 else 1) - 1
            screen.row = min(max(0, row), screen.height - 1)
            screen.col = min(max(0, col), screen.width - 1)
        elif final == "A":
            screen.row = max(0, screen.row - count)
        elif final == "B":
            screen.row = min(screen.height - 1, screen.row + count)
        elif final == "C":
            screen.col = min(screen.width - 1, screen.col + count)
        elif final == "D":
            screen.col = max(0, screen.col - count)
        elif final == "E":
            screen.row = min(screen.height - 1, screen.row + count)
            screen.col = 0
        elif final == "F":
            screen.row = max(0, screen.row - count)
            screen.col = 0
        elif final == "G":
            value = numbers[0] if numbers and numbers[0] > 0 else 1
            screen.col = min(screen.width - 1, max(0, value - 1))
        elif final == "d":
            value = numbers[0] if numbers and numbers[0] > 0 else 1
            screen.row = min(screen.height - 1, max(0, value - 1))
        elif final == "J":
            mode = numbers[0] if numbers else 0
            if mode == 0:
                screen.clear_row(screen.row, screen.col, screen.width)
                for row in range(screen.row + 1, screen.height):
                    screen.clear_row(row, 0, screen.width)
            elif mode == 1:
                for row in range(screen.row):
                    screen.clear_row(row, 0, screen.width)
                screen.clear_row(screen.row, 0, screen.col + 1)
            else:
                screen.clear()
        elif final == "K":
            mode = numbers[0] if numbers else 0
            if mode == 0:
                screen.clear_row(screen.row, screen.col, screen.width)
            elif mode == 1:
                screen.clear_row(screen.row, 0, screen.col + 1)
            else:
                screen.clear_row(screen.row, 0, screen.width)
        elif final == "X":
            screen.clear_row(screen.row, screen.col, screen.col + count)
        elif final == "P":
            row = screen.row
            start = min(screen.col, screen.width)
            end = min(start + count, screen.width)
            for col in range(start, screen.width):
                source = col + (end - start)
                screen.cells[row][col] = (
                    screen.cells[row][source] if source < screen.width else " "
                )
        elif final == "@":
            row = screen.row
            start = min(screen.col, screen.width)
            end = min(start + count, screen.width)
            for col in range(end - 1, start - 1, -1):
                dest = col + (end - start)
                if dest < screen.width:
                    screen.cells[row][dest] = screen.cells[row][col]
            screen.clear_row(row, start, end)
        elif final in ("h", "l") and private and "1049" in text and final == "h":
            screen.clear()
            screen.row = 0
            screen.col = 0

    def feed(self, text):
        index = 0
        while index < len(text):
            character = text[index]
            if self.mode == "ground":
                if character == "\x1b":
                    self.mode = "escape"
                    index += 1
                elif character < " ":
                    if character == "\r":
                        self.screen.col = 0
                    elif character == "\n":
                        self.screen.row += 1
                        if self.screen.row >= self.screen.height:
                            self.screen.scroll_up()
                    elif character == "\b":
                        self.screen.col = max(0, self.screen.col - 1)
                    elif character == "\t":
                        self.screen.col = min(
                            self.screen.width - 1,
                            ((self.screen.col // 8) + 1) * 8,
                        )
                    index += 1
                else:
                    self.screen.put(character)
                    index += 1
            elif self.mode == "escape":
                index += 1
                if character == "[":
                    self.mode = "csi"
                    self.params = []
                elif character == "]":
                    self.mode = "osc"
                elif character in "()*+":
                    self.mode = "charset"
                elif character in "P^_":
                    self.mode = "ignored"
                else:
                    self.mode = "ground"
            elif self.mode == "charset":
                index += 1
                self.mode = "ground"
            elif self.mode in ("osc", "ignored"):
                index += 1
                if character == "\x07":
                    self.mode = "ground"
                elif character == "\x1b":
                    self.mode = "escape"
            elif self.mode == "csi":
                index += 1
                if "\x40" <= character <= "\x7e":
                    params = self.params
                    self.params = []
                    self.mode = "ground"
                    self.apply_csi(params, character)
                elif len(self.params) < 64:
                    self.params.append(character)


class Cockpit:
    def __init__(self, binary, home, empty_path, tmpdir, args, extra_env=None, width=132, height=38):
        self.binary = str(Path(binary).resolve())
        self.home = str(Path(home).resolve())
        self.width = int(width)
        self.height = int(height)
        env = {
            "HOME": self.home,
            "PATH": str(Path(empty_path).resolve()),
            "TMPDIR": str(Path(tmpdir).resolve()),
            "LANG": "C.UTF-8",
            "TERM": "xterm-256color",
        }
        if extra_env:
            env.update(extra_env)
        gate_read, gate_write = os.pipe()
        pid, fd = pty.fork()
        if pid == 0:
            try:
                os.close(gate_write)
                if os.read(gate_read, 1) != b"1":
                    os._exit(1)
                os.close(gate_read)
                os.chdir(self.home)
                os.execve(self.binary, [self.binary, *args], env)
            except BaseException as error:  # pragma: no cover - exec failure path
                print(f"cockpit exec failed: {error}", file=sys.stderr, flush=True)
                os._exit(127)
        os.close(gate_read)
        self.pid = pid
        self.fd = fd
        try:
            fcntl.ioctl(
                fd,
                termios.TIOCSWINSZ,
                struct.pack("HHHH", self.height, self.width, 0, 0),
            )
        finally:
            os.write(gate_write, b"1")
            os.close(gate_write)
        os.set_blocking(fd, False)
        self.parser = Parser(self.width, self.height)
        self.decoder = codecs.getincrementaldecoder("utf-8")(errors="replace")
        self.transcript = bytearray()
        self.eof = False
        self.child_status = None

    def screen(self):
        return self.parser.screen.text()

    def transcript_text(self):
        return self.transcript.decode("utf-8", errors="replace")

    def poll_child(self):
        if self.child_status is not None:
            return self.child_status
        try:
            waited, status = os.waitpid(self.pid, os.WNOHANG)
        except ChildProcessError:
            self.child_status = 0
            return self.child_status
        if waited == self.pid:
            self.child_status = status
        return self.child_status

    def pump(self, timeout):
        if self.eof:
            return False
        try:
            ready, _, _ = select.select([self.fd], [], [], timeout)
        except InterruptedError:
            return False
        if not ready:
            return False
        while True:
            try:
                chunk = os.read(self.fd, 65536)
            except OSError as error:
                if error.errno in (errno.EAGAIN, errno.EWOULDBLOCK):
                    break
                if error.errno == errno.EIO:
                    self.eof = True
                    break
                raise
            if not chunk:
                self.eof = True
                break
            self.transcript.extend(chunk)
            self.parser.feed(self.decoder.decode(chunk))
        return True

    def wait(self, present, absent=(), timeout=45.0):
        present = list(present)
        absent = list(absent)
        started = time.monotonic()
        deadline = started + timeout
        while True:
            self.pump(0.04)
            while self.pump(0):
                pass
            screen = self.screen()
            if all(token in screen for token in present) and all(
                token not in screen for token in absent
            ):
                return screen
            status = self.poll_child()
            if self.eof and status is not None:
                raise RuntimeError(
                    f"cockpit exited before {present!r} without {absent!r}; status={status}\n"
                    f"--- screen ---\n{screen}\n--- transcript tail ---\n"
                    f"{self.transcript_text()[-2000:]!r}"
                )
            if time.monotonic() >= deadline:
                raise RuntimeError(
                    f"timed out after {timeout}s waiting for {present!r} without {absent!r}\n"
                    f"--- screen ---\n{screen}\n--- transcript tail ---\n"
                    f"{self.transcript_text()[-2000:]!r}"
                )
            remaining = max(0.01, min(0.05, deadline - time.monotonic()))
            select.select([self.fd] if not self.eof else [], [], [], remaining)

    def key(self, text):
        pending = text.encode("utf-8")
        deadline = time.monotonic() + TIMEOUT_KEY
        while pending:
            if time.monotonic() >= deadline:
                raise RuntimeError(f"timed out writing cockpit key {text!r}")
            try:
                _, writable, _ = select.select([], [self.fd], [], 0.05)
            except InterruptedError:
                continue
            if not writable:
                continue
            try:
                written = os.write(self.fd, pending)
            except OSError as error:
                if error.errno in (errno.EAGAIN, errno.EWOULDBLOCK):
                    continue
                raise RuntimeError(f"cannot write cockpit key {text!r}: {error}") from error
            pending = pending[written:]

    def quit(self):
        if self.poll_child() is not None:
            return
        try:
            self.key("q")
        except OSError:
            pass
        deadline = time.monotonic() + 5.0
        while time.monotonic() < deadline:
            self.pump(0.05)
            if self.poll_child() is not None:
                return
        try:
            self.key("\x1b")
        except OSError:
            pass
        time.sleep(0.1)
        try:
            self.key("q")
        except OSError:
            pass
        deadline = time.monotonic() + 2.0
        while time.monotonic() < deadline:
            self.pump(0.05)
            if self.poll_child() is not None:
                return
        try:
            os.killpg(self.pid, signal.SIGKILL)
        except ProcessLookupError:
            try:
                os.kill(self.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        try:
            os.waitpid(self.pid, 0)
        except ChildProcessError:
            pass
        self.child_status = -1

    def close(self):
        try:
            if self.poll_child() is None:
                try:
                    os.killpg(self.pid, signal.SIGKILL)
                except ProcessLookupError:
                    try:
                        os.kill(self.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                try:
                    os.waitpid(self.pid, 0)
                except ChildProcessError:
                    pass
            try:
                os.close(self.fd)
            except OSError:
                pass
        finally:
            pass


def load_manifest(path):
    with open(path, encoding="utf-8") as handle:
        return json.load(handle)


def assert_private_absent(cockpit, forbidden, label):
    text = cockpit.transcript_text()
    screen = cockpit.screen()
    for token in forbidden:
        if token in text or token in screen:
            raise RuntimeError(
                f"{label}: private sentinel leaked: {token!r}\n--- screen ---\n{screen}"
            )


def clear_search(cockpit, search, expected_roster=None):
    cockpit.key("\x1b")
    present = ["AGENTURM", "Enter Review"] + (expected_roster or [])
    cockpit.wait(present, absent=[search])


def assert_prompts_not_in_roster_names(cockpit, prompts, label):
    screen = cockpit.screen()
    for line in screen.splitlines():
        left = line.split("│", 1)[0] if "│" in line else line
        for prompt in prompts:
            if prompt and prompt in left:
                raise RuntimeError(
                    f"{label}: prompt text leaked into the roster list: {prompt!r}\n{screen}"
                )


def inspect_project_context(cockpit, manifest, private):
    entry = manifest["project"]
    cockpit.key("/")
    cockpit.key(entry["search"])
    cockpit.key("\r")
    cockpit.wait(["1 shown"], absent=["Enter / Esc keep search"])
    cockpit.key("\x1b")
    cockpit.wait([entry["title"]], absent=["1 shown"])
    cockpit.key("\r")
    screen = cockpit.wait(
        ["Review", "Prompts", "REQUEST", "Next", entry["title"]],
        absent=private,
    )
    collapsed = " ".join(screen.split())
    assert "Review Prompts Changes Activity" in collapsed, screen
    assert entry["title"] in screen, screen
    assert manifest["project_label"] in screen, screen
    assert "Next" in screen, screen
    cockpit.key("I")
    cockpit.wait(["Inspect", "Details"], absent=private)
    cockpit.key("details")
    cockpit.key("\r")
    screen = cockpit.wait(
        ["Runtime", "Project", manifest["project_label"]],
        absent=private,
    )
    cockpit.key("#")
    screen = cockpit.wait(
        ["Project source", manifest["project_source"]],
        absent=private,
    )
    cockpit.key("#")
    cockpit.key("\x1b")
    cockpit.wait(["AGENTURM", entry["title"]], absent=private)
    return screen


def run_decision_home(cockpit, manifest):
    private = manifest["private_sentinels"]
    screen = cockpit.wait(
        ["Agenturm Home", "Saved history"],
        absent=private,
        timeout=60,
    )
    if not any(
        section in screen
        for section in ("Needs a response", "Working", "Ready for review", "Recently finished")
    ):
        raise RuntimeError(f"decision Home has no recorded-state section\n{screen}")
    assert_private_absent(cockpit, private, "decision Home")
    cockpit.quit()


def run_full(cockpit, manifest, live):
    private = manifest["private_sentinels"]
    titles = manifest["roster_titles"]
    fallbacks = manifest["fallback_titles"]
    if live:
        # A fresh live cockpit offers the local tracing setup before the roster.
        cockpit.wait(["Enable local OpenTelemetry tracing"], absent=private, timeout=60)
        cockpit.key("S")
        cockpit.wait(
            ["AGENTURM", "1 Agents"],
            absent=["Local tracing", "Enable local OpenTelemetry tracing"],
            timeout=60,
        )
    screen = cockpit.wait(
        ["AGENTURM", "Enter Review"] + titles + fallbacks + [manifest["project_label"]],
        timeout=60,
    )
    for title in titles + fallbacks:
        if title not in screen:
            raise RuntimeError(f"roster is missing {title!r}\n{screen}")
    assert_prompts_not_in_roster_names(
        cockpit, [item["prompt"] for item in manifest["providers"]], "roster"
    )
    assert_private_absent(cockpit, private, "roster")
    inspect_project_context(cockpit, manifest, private)
    assert_private_absent(cockpit, private, "project context")

    entries = manifest["providers"]
    for index, entry in enumerate(entries):
        cockpit.key("/")
        cockpit.key(entry["search"])
        cockpit.key("\r")
        cockpit.wait(["1 shown"], absent=["Enter / Esc keep search"])
        cockpit.key("P")
        screen = cockpit.wait([entry["prompt"]], absent=private)
        if "Prompt · readable" not in screen and "Prompt · captured text" not in screen:
            raise RuntimeError(
                f"P did not open the prompt reader for {entry['provider']}\n{screen}"
            )
        for earlier in entries[:index]:
            if earlier["prompt"] in screen:
                raise RuntimeError(
                    f"stale {earlier['provider']} prompt remained visible while opening "
                    f"{entry['provider']}\n{screen}"
                )
        cockpit.key("\x1b")
        cockpit.wait(
            ["AGENTURM", "1 shown"],
            absent=["Prompt · readable", "Prompt · captured text"],
        )
        clear_search(cockpit, entry["search"], [manifest["project_label"]])

    mutation = manifest["mutation"]
    source = Path(mutation["source_path"])
    cockpit.key("/")
    cockpit.key(mutation["search"])
    cockpit.key("\r")
    cockpit.wait(["1 shown"], absent=["Enter / Esc keep search"])
    cockpit.key("P")
    reader = cockpit.wait([mutation["prompt"]], absent=private)
    if "Prompt · readable" not in reader and "Prompt · captured text" not in reader:
        raise RuntimeError(f"P did not open the prompt reader for mutation\n{reader}")
    cockpit.key("\x1b")
    cockpit.wait(
        ["AGENTURM", "1 shown"],
        absent=["Prompt · readable", "Prompt · captured text"],
    )
    if not live:
        replacement = source.with_name(f".{source.name}.verifier-replacement")
        shutil.copyfile(source, replacement)
        os.replace(replacement, source)
        cockpit.key("P")
        screen = cockpit.wait(["Could not read prompt source"], absent=[mutation["prompt"]])
        if mutation["prompt"] in screen:
            raise RuntimeError("replaced source still revealed the prior prompt")
        cockpit.key("\x1b")
        cockpit.wait(
            ["AGENTURM", "1 shown"],
            absent=[mutation["prompt"], "Could not read prompt source"],
        )
    original_bytes = source.read_bytes()
    source.unlink()
    cockpit.key("P")
    screen = cockpit.wait(["Could not read prompt source"], absent=[mutation["prompt"]])
    if mutation["prompt"] in screen:
        raise RuntimeError("missing source still revealed the prior prompt")
    assert_private_absent(cockpit, private, "mutation refusal")
    cockpit.key("\x1b")
    screen = cockpit.wait(
        ["AGENTURM", "1 shown"],
        absent=[mutation["prompt"], "Could not read prompt source"],
    )
    if "1 shown" not in screen:
        raise RuntimeError(f"retained roster row disappeared after source removal\n{screen}")
    if live:
        # Restore the synthetic source for the post-startup diagnostics check;
        # the refusal above was proven while the configured source was absent.
        source.write_bytes(original_bytes)
    clear_search(cockpit, mutation["search"], [manifest["project_label"]])
    assert_private_absent(cockpit, private, "full scenario")
    cockpit.quit()


def run_prompts101(cockpit, manifest):
    private = manifest["private_sentinels"]
    screen = cockpit.wait(
        ["AGENTURM", "Enter Review", manifest["title"]],
        absent=private,
        timeout=60,
    )
    assert manifest["title"] in screen, screen
    cockpit.key("\r")
    screen = cockpit.wait(
        ["Review", "Prompts", "REQUEST", "Next", manifest["title"]],
        absent=private,
    )
    collapsed = " ".join(screen.split())
    assert "Review Prompts Changes Activity" in collapsed, screen
    assert manifest["title"] in screen, screen
    assert "Next" in screen, screen
    cockpit.key("\x1b[C")
    cockpit.wait(
        ["Requests", "Enter to read this prompt."],
        absent=private,
    )
    cockpit.key("\x1b[H")
    cockpit.wait(["2026-11-20 12:00:01"], absent=private)
    cockpit.key("[")
    cockpit.wait(["2026-11-20 12:00:00"], absent=private)
    cockpit.key("\x1b[H")
    cockpit.wait(["Enter to read this prompt."], absent=[manifest["oldest"]])
    cockpit.key("\r")
    cockpit.wait([manifest["oldest"]], absent=private)
    cockpit.key("\x1b")
    cockpit.wait(["Enter to read this prompt."], absent=[manifest["oldest"]])
    cockpit.key("\x1b")
    screen = cockpit.wait(
        ["Review", "Prompts", "REQUEST", "Next", manifest["title"]],
        absent=private + ["Enter to read this prompt."],
    )
    assert manifest["title"] in screen, screen
    assert "Next" in screen, screen
    # Review preserves the earliest assignment, so the oldest request text may
    # legitimately appear here; the prompt navigator must be closed and the
    # selected session identity restored.
    cockpit.key("\x1b")
    screen = cockpit.wait(
        ["AGENTURM", "Enter Review", manifest["title"]],
        absent=private + ["Enter to read this prompt."],
    )
    assert manifest["title"] in screen, screen
    assert_prompts_not_in_roster_names(cockpit, [manifest["oldest"]], "101 roster")
    assert_private_absent(cockpit, private, "101-prompt pagination")
    cockpit.quit()


def run_local_time(cockpit, manifest, timezone, expected_today):
    private = manifest["private_sentinels"]
    boundary = manifest["boundary_name"]
    before = manifest["before_name"]
    screen = cockpit.wait(
        ["AGENTURM", boundary, before],
        absent=private,
        timeout=60,
    )
    assert boundary in screen and before in screen, screen
    cockpit.key("T")
    if timezone == manifest["timezone"]:
        assert expected_today == 1, expected_today
        screen = cockpit.wait(
            ["AGENTURM", "Today", "1 shown", boundary],
            absent=[before, *private],
        )
        assert boundary in screen and before not in screen, screen
    else:
        assert expected_today != 1, expected_today
        if expected_today == 0:
            screen = cockpit.wait(
                ["AGENTURM", "Today", "0 shown", "No sessions updated today"],
                absent=[boundary, before, *private],
            )
        else:
            screen = cockpit.wait(
                ["AGENTURM", "Today", f"{expected_today} shown", boundary, before],
                absent=private,
            )
            assert boundary in screen and before in screen, screen
    cockpit.key("O")
    restored = cockpit.wait(
        ["AGENTURM", "2 shown", boundary, before],
        absent=[*private, "Today"],
    )
    assert boundary in restored and before in restored, restored
    assert_private_absent(cockpit, private, f"local time {timezone}")
    cockpit.quit()


def add_common(parser):
    parser.add_argument("--manifest", type=Path, required=True)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--home", type=Path, required=True)
    parser.add_argument("--empty-path", type=Path, required=True)
    parser.add_argument("--tmpdir", type=Path, required=True)


def time_fixture(home, timezone):
    home = home.resolve()
    session_dir = home / ".pi/agent/sessions/local"
    session_dir.mkdir(parents=True, exist_ok=True)
    old_tz = os.environ.get("TZ")
    os.environ["TZ"] = timezone
    time.tzset()
    now = time.time()
    local = time.localtime(now)
    midnight = time.mktime((local.tm_year, local.tm_mon, local.tm_mday, 0, 0, 0, 0, 0, -1))
    boundary = int(midnight)
    before = boundary - 1
    os.environ["TZ"] = "UTC"
    time.tzset()
    utc_now = time.gmtime(now)
    utc_start = int(
        time.mktime(
            (
                utc_now.tm_year,
                utc_now.tm_mon,
                utc_now.tm_mday,
                0,
                0,
                0,
                0,
                0,
                -1,
            )
        )
    )
    # time.mktime interprets in the current TZ (UTC here), so this is UTC midnight.
    utc_end = utc_start + 86400
    utc_expected = sum(utc_start <= stamp < utc_end for stamp in (boundary, before))
    if old_tz is None:
        os.environ.pop("TZ", None)
    else:
        os.environ["TZ"] = old_tz
    time.tzset()

    def iso(seconds):
        return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(seconds))

    boundary_name = "Local midnight boundary"
    before_name = "Before local midnight"
    boundary_prompt = "synthetic local midnight prompt"
    before_prompt = "synthetic previous second prompt"

    def write_file(name, session_id, title, prompt, timestamp):
        rows = [
            {"type": "session", "id": session_id, "timestamp": timestamp},
            {"type": "session_info", "sessionId": session_id, "name": title},
            {
                "type": "message",
                "id": f"{session_id}-turn",
                "timestamp": timestamp,
                "message": {"role": "user", "content": prompt},
            },
        ]
        with (session_dir / name).open("w", encoding="utf-8") as handle:
            for row in rows:
                handle.write(json.dumps(row, ensure_ascii=False) + "\n")

    write_file("boundary.jsonl", "pi-local-boundary", boundary_name, boundary_prompt, iso(boundary))
    write_file("before.jsonl", "pi-local-before", before_name, before_prompt, iso(before))
    print(
        json.dumps(
            {
                "timezone": timezone,
                "utc_expected_today": utc_expected,
                "boundary_name": boundary_name,
                "before_name": before_name,
                "boundary_prompt": boundary_prompt,
                "before_prompt": before_prompt,
                "boundary_source": str(session_dir / "boundary.jsonl"),
                "before_source": str(session_dir / "before.jsonl"),
            }
        )
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    subparsers = parser.add_subparsers(dest="command", required=True)

    time_parser = subparsers.add_parser("time-fixture")
    time_parser.add_argument("--home", type=Path, required=True)
    time_parser.add_argument("--tz", default="America/Los_Angeles")

    home_parser = subparsers.add_parser("home")
    add_common(home_parser)
    home_parser.add_argument("--db", type=Path, required=True)
    home_parser.add_argument("--width", type=int, default=160)
    home_parser.add_argument("--height", type=int, default=44)

    full_parser = subparsers.add_parser("full")
    add_common(full_parser)
    full_parser.add_argument("--db", type=Path, required=True)
    full_parser.add_argument("--width", type=int, default=160)
    full_parser.add_argument("--height", type=int, default=44)

    live_parser = subparsers.add_parser("live")
    add_common(live_parser)
    live_parser.add_argument("--width", type=int, default=160)
    live_parser.add_argument("--height", type=int, default=44)

    prompts_parser = subparsers.add_parser("prompts101")
    add_common(prompts_parser)
    prompts_parser.add_argument("--db", type=Path, required=True)
    prompts_parser.add_argument("--width", type=int, default=132)
    prompts_parser.add_argument("--height", type=int, default=38)

    time_parser_cockpit = subparsers.add_parser("local-time")
    add_common(time_parser_cockpit)
    time_parser_cockpit.add_argument("--db", type=Path, required=True)
    time_parser_cockpit.add_argument("--timezone", required=True)
    time_parser_cockpit.add_argument("--utc-expected-today", type=int, required=True)
    time_parser_cockpit.add_argument("--width", type=int, default=120)
    time_parser_cockpit.add_argument("--height", type=int, default=36)

    args = parser.parse_args()
    if args.command == "time-fixture":
        time_fixture(args.home, args.tz)
        return 0
    manifest = load_manifest(args.manifest)
    if args.command == "home":
        cockpit = Cockpit(
            args.binary,
            args.home,
            args.empty_path,
            args.tmpdir,
            ["cockpit", "--db", str(args.db.resolve())],
            extra_env={"AGENTURM_DECISION_HOME": "1"},
            width=args.width,
            height=args.height,
        )
        try:
            run_decision_home(cockpit, manifest)
        finally:
            cockpit.close()
        print("Verified packaged opt-in decision Home on saved history")
    elif args.command == "full":
        cockpit = Cockpit(
            args.binary,
            args.home,
            args.empty_path,
            args.tmpdir,
            ["cockpit", "--db", str(args.db.resolve())],
            width=args.width,
            height=args.height,
        )
        try:
            run_full(cockpit, manifest, live=False)
        finally:
            cockpit.close()
        print(
            "Verified packaged explicit cockpit: roster names/project, all five prompt "
            "lists/reveals, replaced/missing source refusal"
        )
    elif args.command == "live":
        cockpit = Cockpit(
            args.binary,
            args.home,
            args.empty_path,
            args.tmpdir,
            ["cockpit"],
            width=args.width,
            height=args.height,
        )
        try:
            run_full(cockpit, manifest, live=True)
        finally:
            cockpit.close()
        print(
            "Verified packaged live cockpit: bundled discovery/collection, roster "
            "names/project, all five prompt reveals, removed source refusal"
        )
    elif args.command == "prompts101":
        cockpit = Cockpit(
            args.binary,
            args.home,
            args.empty_path,
            args.tmpdir,
            ["cockpit", "--db", str(args.db.resolve())],
            width=args.width,
            height=args.height,
        )
        try:
            run_prompts101(cockpit, manifest)
        finally:
            cockpit.close()
        print("Verified packaged cockpit 101-prompt pagination: older-page load and oldest request read")
    elif args.command == "local-time":
        for timezone, expected in (
            (args.timezone, 1),
            ("UTC", args.utc_expected_today),
        ):
            cockpit = Cockpit(
                args.binary,
                args.home,
                args.empty_path,
                args.tmpdir,
                ["cockpit", "--db", str(args.db.resolve())],
                extra_env={"TZ": timezone},
                width=args.width,
                height=args.height,
            )
            try:
                run_local_time(cockpit, manifest, timezone, expected)
            finally:
                cockpit.close()
        print(
            "Verified packaged local calendar boundary: Today=1 at local midnight in "
            f"{args.timezone}, UTC count={args.utc_expected_today}"
        )
    return 0


if __name__ == "__main__":
    sys.exit(main())
