#!/usr/bin/env python3
"""Capture a reproducible before-state baseline for the decision-home work.

Replays the pinned default Agents surface and the opt-in evidence review inbox
(`AGENTURM_EVIDENCE_INBOX=1`) against disposable synthetic metadata only, in a
fresh isolated HOME per cockpit run, at 80x24 and 120x30. Records:

- git base/head SHA, binary + helper SHA-256 and version, hardware and data mode
- automated first-useful-paint and key-to-evidence timings (not human results)
- exact keys sent, visible labels and full terminal screens for each step
- the current fail -> pass -> later-edit path from Agents and from the inbox
- wrong-owner observations for same-title runs sharing a synthetic session ID
- actual CLI command outputs used to inspect the synthetic archives

Usage:
  UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B \
    scripts/usability/decision_baseline.py --bin-dir <target/debug> \
    --output /tmp/opencode/decision-baseline.json

  python3 -B scripts/usability/decision_baseline.py --self-check

This script is automated synthetic replay only. It records no human timings,
participants or answers, and never reads an operator database, native provider
transcript, network or real home directory.
"""

import argparse
import hashlib
import json
import os
import platform
import re
import shlex
import subprocess
import sys
import tempfile
import time
from datetime import UTC, datetime
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import decision_journeys as dj
from audit import terminal
from fixture import CANARY

ROOT = Path(__file__).resolve().parents[2]
PINNED_BASE_SHA = "9d65937daff73dcfde59098bef606e9613b1aa3f"
SCHEMA = "agenturm-decision-baseline/1"
WAIT_TIMEOUT = 20
TIMING_KIND = "automated_pty_latency_not_human_results"
DEFAULT_SIZES = [(80, 24), (120, 30)]
SCENARIOS = ["review_chronology", "wrong_owner_same_title"]
ARMS = ["default_agents", "opt_in_inbox"]
REQUIRED_BINARIES = (
    "agenturm",
    "agenturm-plugin-host",
    "agenturm-pi-harness",
    "agenturm-claude-harness",
    "agenturm-codex-harness",
)
OWNER_NAMES = ("Claude Code", "Pi", "Codex")
KEY_LABELS = {
    "\r": "Enter",
    "\x1b": "Esc",
    "\x12": "Ctrl+R",
    "N": "N",
    "j": "j",
    "q": "q",
    "1": "1",
}
KEY_DESCRIPTIONS = {
    "\r": "Enter",
    "\x1b": "Esc (back)",
    "\x12": "Ctrl+R (Review chronology)",
    "N": "N (Recorded failures)",
    "j": "j (select next run)",
    "q": "q (quit)",
    "1": "1 (Agents / command center)",
}


def compact(text):
    return "".join(text.split())


def compact_label(text):
    """Compact screen text while dropping pane borders that split wrapped labels."""
    return "".join(
        character for character in text if not character.isspace() and character != "│"
    )


def pane_variants(screen):
    """Return full-screen and per-pane compactions for two-column layouts."""
    variants = [compact_label(screen)]
    if "│" in screen:
        left = []
        right = []
        for line in screen.splitlines():
            parts = line.split("│", 1)
            left.append(parts[0])
            right.append(parts[1] if len(parts) > 1 else "")
        variants.append(compact_label("\n".join(left)))
        variants.append(compact_label("\n".join(right)))
    return variants


def screen_has(screen, phrase):
    """Match a visible label even when a narrow pane wraps inside a word."""
    if phrase in screen:
        return True
    target = compact_label(phrase)
    return any(target in variant for variant in pane_variants(screen))


def screen_has_word(screen, word):
    return re.search(rf"(?<![A-Za-z]){re.escape(word)}(?![A-Za-z])", screen) is not None


def owner_labels_in_screen(screen):
    return [owner for owner in OWNER_NAMES if screen_has_word(screen, owner)]


def sha256_file(path):
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def run_git(*args):
    result = subprocess.run(
        ["git", "-C", str(ROOT), *args],
        capture_output=True,
        text=True,
        check=False,
    )
    return result.returncode, result.stdout.strip(), result.stderr.strip()


def read_cpu_model():
    try:
        for line in Path("/proc/cpuinfo").read_text(encoding="utf-8").splitlines():
            if line.lower().startswith("model name") and ":" in line:
                value = line.split(":", 1)[1].strip()
                if value:
                    return value
    except OSError:
        pass
    return platform.processor() or platform.machine()


def read_memory_gib():
    try:
        for line in Path("/proc/meminfo").read_text(encoding="utf-8").splitlines():
            if line.startswith("MemTotal:"):
                kib = int(line.split()[1])
                return round(kib / (1024 * 1024), 2)
    except (OSError, ValueError, IndexError):
        pass
    return None


def pyte_version():
    try:
        import importlib.metadata

        return importlib.metadata.version("pyte")
    except Exception:
        return None


def metadata_hardware():
    return {
        "platform": platform.platform(),
        "system": platform.system(),
        "release": platform.release(),
        "machine": platform.machine(),
        "processor": platform.processor() or platform.machine(),
        "cpu_model": read_cpu_model(),
        "logical_cpus": os.cpu_count(),
        "memory_gib": read_memory_gib(),
        "python": platform.python_version(),
        "pyte": pyte_version(),
    }


def metadata_git(base_sha):
    head_code, head, _ = run_git("rev-parse", "HEAD")
    branch_code, branch, _ = run_git("branch", "--show-current")
    subject_code, subject, _ = run_git("log", "-1", "--format=%s")
    status_code, status, _ = run_git("status", "--porcelain")
    ancestor_code, _, _ = run_git("merge-base", "--is-ancestor", base_sha, "HEAD")
    diff_code, _, _ = run_git(
        "diff", "--quiet", base_sha, "HEAD", "--", "crates", "Cargo.toml", "Cargo.lock"
    )
    return {
        "head_sha": head if head_code == 0 else None,
        "head_subject": subject if subject_code == 0 else None,
        "head_parent_sha": (
            run_git("rev-parse", "HEAD^")[1] if head_code == 0 else None
        ),
        "branch": branch if branch_code == 0 and branch else None,
        "pinned_base_sha": base_sha,
        "pinned_base_is_ancestor_of_head": ancestor_code == 0,
        "rust_sources_match_pinned_base": diff_code == 0,
        "worktree_dirty": bool(status) if status_code == 0 else None,
        "status_porcelain": status.splitlines() if status_code == 0 and status else [],
    }


def metadata_binary(bin_dir):
    bin_dir = bin_dir.resolve()
    missing = [name for name in REQUIRED_BINARIES if not (bin_dir / name).is_file()]
    if missing:
        raise ValueError(
            "missing required pinned binaries in "
            f"{bin_dir}: {', '.join(missing)}. Build from the pinned checkout with: "
            "bash /home/abhishekash/abhi-codes/agentic/agenturm-tools/run-cargo.sh "
            "cargo build -p agenturm-app --bin agenturm --locked (and the plugin host / "
            "pi, claude, codex harness bins needed by the synthetic archive)."
        )
    binaries = {}
    for name in REQUIRED_BINARIES:
        path = bin_dir / name
        binaries[name] = {
            "path": str(path),
            "sha256": sha256_file(path),
            "bytes": path.stat().st_size,
        }
    with tempfile.TemporaryDirectory(prefix="agenturm-baseline-version-") as tmp:
        env = {
            "PATH": os.defpath,
            "LANG": "C.UTF-8",
            "HOME": tmp,
            "XDG_CONFIG_HOME": str(Path(tmp) / ".config"),
            "XDG_STATE_HOME": str(Path(tmp) / ".local/state"),
            "XDG_DATA_HOME": str(Path(tmp) / ".local/share"),
            "XDG_CACHE_HOME": str(Path(tmp) / ".cache"),
            "XDG_RUNTIME_DIR": str(Path(tmp) / "runtime"),
            "TMPDIR": str(Path(tmp) / "tmp"),
        }
        result = subprocess.run(
            [str(bin_dir / "agenturm"), "--version"],
            capture_output=True,
            text=True,
            env=env,
            cwd=tmp,
            timeout=15,
            check=False,
        )
    return {
        "bin_dir": str(bin_dir),
        "binaries": binaries,
        "version": result.stdout.strip(),
        "version_command": {
            "command": "$AGENTURM --version",
            "exit_code": result.returncode,
            "stdout": result.stdout,
            "stderr": result.stderr,
        },
    }


def sanitize_text(text, fixture):
    if CANARY in text:
        text = text.replace(CANARY, "[redacted-canary]")
    replacements = [
        (str(fixture.home.resolve()), "$HOME"),
        (str(fixture.home), "$HOME"),
        (str(fixture.bin.resolve()), "$BIN_DIR"),
        (str(fixture.bin), "$BIN_DIR"),
        (str(fixture.db.resolve()), "$HOME/history.sqlite"),
        (str(fixture.db), "$HOME/history.sqlite"),
    ]
    for old, new in replacements:
        if old:
            text = text.replace(old, new)
    return text


def sanitize_argv(argv, fixture):
    rendered = []
    for index, value in enumerate(argv):
        if index == 0:
            rendered.append("$AGENTURM")
            continue
        item = value
        for old, new in (
            (str(fixture.home.resolve()), "$HOME"),
            (str(fixture.home), "$HOME"),
            (str(fixture.bin.resolve()), "$BIN_DIR"),
            (str(fixture.bin), "$BIN_DIR"),
            (str(fixture.db.resolve()), "$HOME/history.sqlite"),
            (str(fixture.db), "$HOME/history.sqlite"),
        ):
            item = item.replace(old, new)
        rendered.append(item)
    return rendered


def capture_command(fixture, args, *, with_db=True):
    full = [str(fixture.bin / "agenturm"), *args]
    if with_db:
        full += ["--db", str(fixture.db)]
    result = subprocess.run(
        full,
        cwd=fixture.home,
        env=fixture.env,
        capture_output=True,
        text=True,
        timeout=30,
        check=False,
    )
    canary_present = CANARY in result.stdout or CANARY in result.stderr
    template = sanitize_argv(full, fixture)
    record = {
        "command": shlex.join(template),
        "argv_template": template,
        "exit_code": result.returncode,
        "stdout": sanitize_text(result.stdout, fixture),
        "stderr": sanitize_text(result.stderr, fixture),
        "canary_was_present": canary_present,
        "canary_redacted": canary_present,
    }
    if result.returncode != 0:
        raise RuntimeError(
            f"baseline command failed ({result.returncode}): {record['command']}\n"
            f"{record['stderr'] or record['stdout']}"
        )
    return record


def build_fixture(scenario, root, binaries, fixture):
    if scenario == "review_chronology":
        f, turn = dj.build_review_archive(root, binaries, fixture)
        return f, {"turn_id": turn}
    if scenario == "wrong_owner_same_title":
        f = dj.build_same_title_archive(root, binaries, fixture)
        return f, {}
    raise ValueError(f"unknown scenario {scenario}")


def parse_failure_output(text):
    lines = [line for line in text.splitlines() if line.strip()]
    candidates = []
    coverage = None
    for line in lines:
        try:
            row = json.loads(line)
        except json.JSONDecodeError:
            continue
        if row.get("type") == "failure_candidate":
            candidates.append(
                {
                    "kind": row.get("kind"),
                    "category": row.get("category"),
                    "reported_result": row.get("reported_result"),
                    "source_id": row.get("source_id"),
                }
            )
        elif row.get("type") == "coverage":
            coverage = row
    return {
        "matched": coverage.get("matched") if coverage else None,
        "coverage": coverage,
        "candidates": candidates,
    }


def parse_task_output(text):
    data = json.loads(text)
    items = data.get("items", [])
    titles = [item.get("title") for item in items]
    counts = {}
    for title in titles:
        counts[title] = counts.get(title, 0) + 1
    return {
        "items": [
            {
                "id": item.get("id"),
                "title": item.get("title"),
                "source_id": (item.get("anchor") or {}).get("source_id"),
                "session_id": (item.get("anchor") or {}).get("session_id"),
                "workspace_directory": item.get("workspace_directory"),
            }
            for item in items
        ],
        "duplicate_titles": sorted(title for title, n in counts.items() if n > 1 and title),
    }


def capture_fixture_commands(scenario, binaries, fixture):
    with tempfile.TemporaryDirectory(prefix=f"agenturm-baseline-cli-{scenario}-") as tmp:
        f, extra = build_fixture(scenario, Path(tmp), binaries, fixture)
        commands = {}

        def add(name, args, *, with_db=True):
            commands[name] = capture_command(f, args, with_db=with_db)

        add("collect_replay", ["collect", "--config", str(f.home / "sources.json")])
        add("task_list", ["task", "list", "--limit", "50"])
        if scenario == "review_chronology":
            add(
                "query_session",
                [
                    "query",
                    "--harness-id",
                    dj.ALPHA,
                    "--session-id",
                    dj.REVIEW_SESSION,
                    "--limit",
                    "50",
                ],
            )
            add(
                "investigate_failures",
                [
                    "investigate",
                    "failures",
                    "--source-id",
                    dj.ALPHA,
                    "--session-id",
                    dj.REVIEW_SESSION,
                ],
            )
            add(
                "review_exact_turn_json",
                [
                    "review",
                    "--harness-id",
                    dj.ALPHA,
                    "--session-id",
                    dj.REVIEW_SESSION,
                    "--turn-id",
                    extra["turn_id"],
                    "--format",
                    "json",
                ],
            )
            facts = derive_review_facts(commands, extra["turn_id"])
        elif scenario == "wrong_owner_same_title":
            for label, source in (
                ("pi", dj.ALPHA),
                ("claude_code", dj.BETA),
                ("codex", dj.GAMMA),
            ):
                add(
                    f"investigate_failures_{label}",
                    [
                        "investigate",
                        "failures",
                        "--source-id",
                        source,
                        "--session-id",
                        dj.SHARED_SESSION,
                    ],
                )
            facts = derive_same_title_facts(commands)
        else:
            raise ValueError(scenario)
        facts["task_list"] = parse_task_output(commands["task_list"]["stdout"])
        return {
            "builder": (
                "decision_journeys.build_review_archive"
                if scenario == "review_chronology"
                else "decision_journeys.build_same_title_archive"
            ),
            "notes": (
                "Synthetic metadata only. Commands ran against a disposable fixture HOME; "
                "temp paths are shown as $HOME/$BIN_DIR, the synthetic privacy canary is "
                "redacted if it ever appears, and collect is an idempotent replay on the "
                "already-collected fixture."
            ),
            "commands": commands,
            "facts": facts,
        }


def derive_review_facts(commands, turn_id):
    query = json.loads(commands["query_session"]["stdout"])
    material = []
    for row in query.get("observations", []):
        observation = row.get("observation", {})
        if observation.get("kind") in {"check", "file_change"}:
            material.append(
                {
                    "kind": observation.get("kind"),
                    "result": observation.get("result"),
                    "files": observation.get("files"),
                    "observed_at_unix_ns": row.get("observed_at_unix_ns"),
                    "event_id": row.get("event_id"),
                }
            )
    material.sort(key=lambda item: int(item.get("observed_at_unix_ns") or 0))
    labels = [
        f"{item['kind']}:{item['result'] or 'reported'}" for item in material
    ]
    failed_index = next(
        (i for i, item in enumerate(material) if item["kind"] == "check" and item["result"] == "failed"),
        None,
    )
    passed_index = next(
        (i for i, item in enumerate(material) if item["kind"] == "check" and item["result"] == "passed"),
        None,
    )
    edit_index = next(
        (i for i, item in enumerate(material) if item["kind"] == "file_change"), None
    )
    exact = json.loads(commands["review_exact_turn_json"]["stdout"])
    exact_kinds = [row["observation"]["kind"] for row in exact.get("observations", [])]
    return {
        "turn_id": turn_id,
        "sequence": labels,
        "fail_pass_edit_sequence": material,
        "failed_before_passed": (
            failed_index is not None and passed_index is not None and failed_index < passed_index
        ),
        "later_edit_after_passed_check": (
            passed_index is not None and edit_index is not None and passed_index < edit_index
        ),
        "exact_turn_review": {
            "observation_kinds": exact_kinds,
            "check_observations": exact_kinds.count("check"),
            "file_change_observations": exact_kinds.count("file_change"),
        },
        "investigate_failures": parse_failure_output(
            commands["investigate_failures"]["stdout"]
        ),
    }


def derive_same_title_facts(commands):
    per_source = {}
    for name in ("pi", "claude_code", "codex"):
        parsed = parse_failure_output(commands[f"investigate_failures_{name}"]["stdout"])
        per_source[name] = {
            "matched": parsed["matched"],
            "failure_kinds": [
                f"{item['kind']}:{item['category']}:{item['reported_result']}"
                for item in parsed["candidates"]
            ],
        }
    return {
        "shared_session_id": dj.SHARED_SESSION,
        "source_ids": {"pi": dj.ALPHA, "claude_code": dj.BETA, "codex": dj.GAMMA},
        "failure_scope_by_source": per_source,
        "pi_has_recorded_failure": per_source["pi"]["matched"] > 0,
        "claude_code_has_recorded_failure": per_source["claude_code"]["matched"] > 0,
    }


def match_count(screen):
    match = re.search(r"(\d+)\s+recorded matches", screen)
    return int(match.group(1)) if match else None


def failure_screen_analysis(screen):
    return {
        "recorded_matches": match_count(screen),
        "shows_failed_check": screen_has(screen, "Check failed · test"),
        "shows_failed_tool": screen_has(screen, "Tool failed · shell"),
        "shows_no_failures_message": screen_has(
            screen, "No failures in the remaining retained scope."
        ),
        "shows_collection_limit": screen_has(screen, "Collection limit"),
    }


def review_screen_analysis(screen):
    required = (
        "Check  test · failed",
        "Check  test · passed",
        "File change  1 reported target",
    )
    positions = [screen.find(label) for label in required]
    order_ok = all(position >= 0 for position in positions) and positions == sorted(positions)
    return {
        "failed_check_visible": screen_has(screen, "Check  test · failed"),
        "passed_check_visible": screen_has(screen, "Check  test · passed"),
        "later_edit_visible": screen_has(screen, "File change  1 reported target"),
        "later_edit_marked_write_unverified": screen_has(screen, "write unverified"),
        "chronology_failed_then_passed_then_edit": order_ok,
        "no_later_check_note_visible": screen_has(
            screen, "No later check recorded in this scope."
        ),
        "current_worktree_claimed": screen_has(screen, "Current worktree"),
    }


def inbox_exact_turn_analysis(screen):
    return {
        "failed_check_visible": screen_has(screen, "Check  test · failed"),
        "passed_check_visible": screen_has(screen, "Check  test · passed"),
        "later_edit_visible": screen_has(screen, "1 reported target · write unverified"),
        "no_check_recorded": screen_has(screen, "No check recorded"),
        "turn_completed_no_check": screen_has(screen, "Turn completed · No check recorded"),
        "current_worktree_claimed": screen_has(screen, "Current worktree"),
        "owner_labels_visible": owner_labels_in_screen(screen),
    }


def default_title_rows(screen):
    return [
        line.strip()
        for line in screen.splitlines()
        if "Checkout review" in line and "Ready" in line and "No recorded project" not in line
    ]


def default_selected_owner(screen):
    for line in screen.splitlines():
        if "›" in line and "Checkout review" in line:
            for owner in OWNER_NAMES:
                if owner in line:
                    return owner
    return None


def inbox_left(screen):
    return [line.split("│", 1)[0] for line in screen.splitlines()]


def inbox_title_rows(screen):
    lines = inbox_left(screen)
    rows = []
    for index, line in enumerate(lines):
        if "Checkout review" in line and line.rstrip().endswith("Review"):
            following = ""
            for next_line in lines[index + 1:]:
                if next_line.strip():
                    following = next_line.strip()
                    break
            rows.append(
                {
                    "title": "Checkout review",
                    "row_line": line.rstrip(),
                    "owner_line": following,
                    "owner_inline": any(owner in line for owner in OWNER_NAMES),
                }
            )
    return rows


def inbox_selected_owner(screen):
    lines = inbox_left(screen)
    for index, line in enumerate(lines):
        if "›" in line and "Checkout review" in line:
            for next_line in lines[index + 1:]:
                stripped = next_line.strip()
                if not stripped:
                    continue
                for owner in OWNER_NAMES:
                    if stripped.startswith(owner + " ·"):
                        return owner
                break
    return None


def find_raw_leaks(screen, values):
    raw = screen
    squashed = compact(screen)
    leaks = []
    for value in dict.fromkeys(values):
        if not value or len(value) < 4:
            continue
        if value in raw or value in squashed:
            leaks.append(value)
    return leaks


def privacy_values(scenario, fixture, extra):
    if scenario == "review_chronology":
        entry = dj.fixture_journey(fixture, "fail_pass_later_edit")
        values = list(entry["decision"]["technical_references"].values())
        values += [dj.ALPHA, dj.REVIEW_SESSION, extra.get("turn_id")]
        return values
    entry = dj.fixture_journey(fixture, "same_title_three_sources")
    values = list(entry["decision"]["technical_references"].values())
    values += [dj.ALPHA, dj.BETA, dj.GAMMA, dj.SHARED_SESSION]
    return values


class PtyRun:
    """Thin timing wrapper around audit.terminal's real PTY driver."""

    def __init__(self, fixture, width, height, *, inbox):
        self.fixture = fixture
        self.width = width
        self.height = height
        self.inbox = inbox
        self.started = time.perf_counter()
        self._ctx = terminal(fixture, width, height, evidence_inbox=inbox)
        self.ready = None
        self.send = None

    def __enter__(self):
        self.send = self._ctx.__enter__()
        self.ready = time.perf_counter()
        return self

    def __exit__(self, *exc):
        return self._ctx.__exit__(*exc)

    def _send_key(self, key, timeout):
        self.send("key", key=key)
        if key == "\x1b":
            # Drain the screen update so a following byte cannot read as Alt+key.
            self.send("wait", present=[], absent=[], timeout=timeout)

    def step(
        self,
        step_id,
        keys,
        present,
        *,
        absent=(),
        labels=(),
        expected_state=None,
        timeout=WAIT_TIMEOUT,
    ):
        started = time.perf_counter()
        for key in keys:
            self._send_key(key, timeout)
        text = self.send(
            "wait", present=list(present), absent=list(absent), timeout=timeout
        )
        ended = time.perf_counter()
        record = {
            "step": step_id,
            "keys": list(keys),
            "key_labels": [KEY_LABELS.get(key, key) for key in keys],
            "key_descriptions": [KEY_DESCRIPTIONS.get(key, key) for key in keys],
            "evidence_tokens": list(present),
            "excluded_tokens": list(absent),
            "timing_kind": TIMING_KIND,
            "automated_ms_from_previous_step": round((ended - started) * 1000, 1),
            "automated_ms_from_driver_ready": round((ended - self.ready) * 1000, 1),
            "visible_labels": {
                label: screen_has(text, label) for label in labels
            },
            "screen": text,
        }
        if expected_state is not None:
            record["expected_state"] = expected_state
        return text, record

    def step_until(
        self,
        step_id,
        keys,
        predicate,
        expected_state,
        *,
        labels=(),
        timeout=WAIT_TIMEOUT,
    ):
        started = time.perf_counter()
        for key in keys:
            self._send_key(key, timeout)
        deadline = time.monotonic() + timeout
        while True:
            text = self.send("wait", present=[], absent=[], timeout=timeout)
            if predicate(text):
                break
            if time.monotonic() >= deadline:
                raise TimeoutError(
                    f"{step_id}: expected state did not appear: {expected_state}\n{text}"
                )
        ended = time.perf_counter()
        record = {
            "step": step_id,
            "keys": list(keys),
            "key_labels": [KEY_LABELS.get(key, key) for key in keys],
            "key_descriptions": [KEY_DESCRIPTIONS.get(key, key) for key in keys],
            "evidence_tokens": [],
            "expected_state": expected_state,
            "timing_kind": TIMING_KIND,
            "automated_ms_from_previous_step": round((ended - started) * 1000, 1),
            "automated_ms_from_driver_ready": round((ended - self.ready) * 1000, 1),
            "visible_labels": {
                label: screen_has(text, label) for label in labels
            },
            "screen": text,
        }
        return text, record


def first_paint_record(run, record, definition):
    record = dict(record)
    record["definition"] = definition
    record["automated_ms_from_spawn_request"] = round(
        run.driver_ready_overhead_ms + record["automated_ms_from_driver_ready"], 1
    )
    record["automated_driver_ready_overhead_ms"] = round(
        run.driver_ready_overhead_ms, 1
    )
    record["timing_kind"] = TIMING_KIND
    return record


def finish(run, key="q"):
    started = time.perf_counter()
    run.send("key", key=key)
    error = None
    clean = False
    try:
        run.send("wait-exit")
        clean = True
    except Exception as exc:  # record and fail below so an invalid replay is visible
        error = str(exc)
    return {
        "keys": [key],
        "key_labels": [KEY_LABELS.get(key, key)],
        "clean_exit": clean,
        "automated_ms": round((time.perf_counter() - started) * 1000, 1),
        "error": error,
    }


def aggregate_visible_labels(step_records):
    observed = {}
    for record in step_records:
        for label, present in record.get("visible_labels", {}).items():
            observed[label] = observed.get(label, False) or bool(present)
    return sorted(label for label, present in observed.items() if present)


def collect_privacy(run, scenario, fixture, extra, screens):
    values = privacy_values(scenario, fixture, extra)
    leaks = []
    for screen in screens:
        if CANARY in screen:
            raise ValueError(f"{scenario}: synthetic privacy canary became visible")
        leaks.extend(find_raw_leaks(screen, values))
    leaks = sorted(set(leaks))
    if leaks:
        raise ValueError(f"{scenario}: raw fixture references leaked to screen: {leaks}")
    return {"raw_reference_leaks": [], "canary_visible": False}


def start_session(fixture, scenario, arm, size, binaries):
    width, height = size
    root = tempfile.TemporaryDirectory(
        prefix=f"agenturm-baseline-{scenario}-{arm}-{width}x{height}-"
    )
    f, extra = build_fixture(scenario, Path(root.name), binaries, fixture)
    run = PtyRun(f, width, height, inbox=(arm == "opt_in_inbox"))
    return root, f, extra, run


def replay_review_default(fixture, binaries, size, fixture_corpus):
    start_tokens = ["Checkout review", "To review", "Ready"]
    labels_start = [
        "Agenturm command center",
        "1 Agents",
        "T Today",
        "[O History",
        "Tasks · Pi",
        "To review",
        "Ready",
        "Checkout review",
        "N Recorded failures",
    ]
    labels_failures = [
        "Recorded failures",
        "Checkout review · Pi · Selected session",
        "Evidence metadata",
        "Tool failed · shell",
        "Check failed · test",
        "2 recorded matches",
        "Page 1 · end of scope",
    ]
    labels_review = [
        "Review",
        "Check timing",
        "No later check recorded in this scope.",
        "Check  test · failed",
        "Tool  shell · failed",
        "Check  test · passed",
        "Tool  shell · succeeded",
        "File change  1 reported target · write unverified",
        "Tool  file · started",
    ]
    root, f, extra, run = start_session(
        fixture, "review_chronology", "default_agents", size, binaries
    )
    try:
        with run:
            run.driver_ready_overhead_ms = (run.ready - run.started) * 1000
            text, first = run.step(
                "first_useful_paint",
                [],
                start_tokens,
                absent=("Refreshing…",),
                labels=labels_start,
            )
            first_paint = first_paint_record(
                run,
                first,
                "First settled default Agents screen with the task row and decision state visible"
                " (no refresh indicator).",
            )
            steps = []
            text, rec = run.step(
                "recorded_failures_pi",
                ["N"],
                [
                    "Recorded failures",
                    "Checkout review · Pi · Selected session",
                    "2 recorded matches",
                    "Check failed · test",
                    "Tool failed · shell",
                ],
                labels=labels_failures,
            )
            rec["analysis"] = failure_screen_analysis(text)
            steps.append(rec)
            text, rec = run.step(
                "back_to_agents",
                ["\x1b"],
                start_tokens,
                absent=("Refreshing…",),
                labels=labels_start,
            )
            steps.append(rec)
            text, rec = run.step(
                "review_chronology",
                ["\x12"],
                [
                    " Review ",
                    "Check timing",
                    "No later check recorded in this scope.",
                    "Check  test · failed",
                    "Check  test · passed",
                    "File change  1 reported target · write unverified",
                ],
                labels=labels_review,
            )
            rec["analysis"] = review_screen_analysis(text)
            steps.append(rec)
            exit_info = finish(run)
            require_clean_exit(exit_info)
            screens = [first["screen"]] + [step["screen"] for step in steps]
            privacy = collect_privacy(
                run, "review_chronology", fixture_corpus, extra, screens
            )
            run_result = {
                "scenario": "review_chronology",
                "arm": "default_agents",
                "size": f"{size[0]}x{size[1]}",
                "environment": {
                    "AGENTURM_EVIDENCE_INBOX": "unset",
                    "isolated_home": True,
                    "TERM": "xterm-256color",
                },
                "first_useful_paint": first_paint,
                "keys_to_evidence": steps,
                "visible_labels": aggregate_visible_labels([first] + steps),
                "fail_pass_edit": {
                    "path": "Default Agents: N opens Recorded failures; Ctrl+R (\\x12) opens session Review chronology.",
                    "default_recorded_failures_visible": steps[0]["analysis"],
                    "review_chronology_visible": steps[2]["analysis"],
                    "keys_to_fail_pass_edit": ["\\x12"],
                },
                "privacy_checks": privacy,
                "exit": exit_info,
            }
            return run_result
    finally:
        root.cleanup()


def replay_review_inbox(fixture, binaries, size, fixture_corpus):
    start_tokens = ["Agenturm · Review", "Runs ·", "Checkout review"]
    labels_start = [
        "Agenturm · Review",
        "Partial history",
        "All 1 · Needs you 0 · Review 1 · Working 0 · Capture 2",
        "Runs ·",
        "Checkout review",
        "Pi · Completed · no check result recorded",
        "Review",
        "Esc Agents",
        "Enter open",
    ]
    labels_detail = [
        "Run detail · Review",
        "Checkout review",
        "Pi",
        "Completed · no check result recorded",
        "Next action  Review the work",
        "Recorded  2026-12-30 09:02:40",
        "Evidence",
        "Outcome · 2026-12-30 09:02:40",
        "# show notes and references",
        "Enter activate",
    ]
    labels_exact = [
        "Review · exact turn",
        "Task  Checkout review",
        "Reported state  completed",
        "Checks and edits",
        "No check recorded in this scope.",
        "Coverage  Recorded turn only",
        "Turn observed  2026-12-30 09:02:40Z",
        "File change  1 reported target · write unverified",
        "Lifecycle  completed",
        "Recorded at  2026-12-30 09:02:30Z",
    ]
    root, f, extra, run = start_session(
        fixture, "review_chronology", "opt_in_inbox", size, binaries
    )
    try:
        with run:
            run.driver_ready_overhead_ms = (run.ready - run.started) * 1000
            text, first = run.step(
                "first_useful_paint",
                [],
                start_tokens,
                labels=labels_start,
            )
            first["analysis"] = {
                "shows_completed_no_check_result": screen_has(
                    text, "Completed · no check result recorded"
                ),
                "shows_recorded_failure": screen_has(text, "Check failed"),
                "needs_you_zero": screen_has(text, "Needs you 0"),
                "partial_history": screen_has(text, "Partial history"),
            }
            first_paint = first_paint_record(
                run,
                first,
                "First opt-in inbox screen with the queue header and Checkout review run visible.",
            )
            steps = []
            text, rec = run.step(
                "open_run_detail",
                ["\r"],
                [
                    "Run detail · Review",
                    "Next action",
                    "Review the work",
                    "Completed · no check result recorded",
                ],
                labels=labels_detail,
            )
            rec["analysis"] = {
                "failed_check_visible": screen_has(text, "Check failed"),
                "passed_check_visible": screen_has(text, "Check passed"),
                "later_edit_visible": screen_has(text, "File change"),
                "evidence_outcome_visible": screen_has(text, "Outcome ·"),
                "next_action_label": "Review the work" if "Review the work" in text else None,
            }
            steps.append(rec)
            text, rec = run.step(
                "activate_review_work",
                ["\r"],
                ["Review · exact turn", "Task  Checkout review"],
                labels=labels_exact,
            )
            analysis = inbox_exact_turn_analysis(text)
            rec["analysis"] = analysis
            steps.append(rec)
            exit_info = finish(run)
            require_clean_exit(exit_info)
            screens = [first["screen"]] + [step["screen"] for step in steps]
            privacy = collect_privacy(
                run, "review_chronology", fixture_corpus, extra, screens
            )
            run_result = {
                "scenario": "review_chronology",
                "arm": "opt_in_inbox",
                "size": f"{size[0]}x{size[1]}",
                "environment": {
                    "AGENTURM_EVIDENCE_INBOX": "1",
                    "isolated_home": True,
                    "TERM": "xterm-256color",
                },
                "first_useful_paint": first_paint,
                "keys_to_evidence": steps,
                "visible_labels": aggregate_visible_labels([first] + steps),
                "fail_pass_edit": {
                    "path": "Opt-in inbox: Enter opens Run detail; Enter activates 'Review the work' -> 'Review · exact turn'.",
                    "initial_inbox_visible": first["analysis"],
                    "run_detail_visible": steps[0]["analysis"],
                    "exact_turn_visible": analysis,
                    "keys_to_fail_pass_edit": ["\\r", "\\r"],
                    "note": (
                        "The inbox detail says 'Completed · no check result recorded' and the"
                        " activated exact-turn view shows the later reported file change but no"
                        " failed or passed check labels ('No check recorded in this scope.')."
                        " The session Review chronology with failed/passed checks is reached from"
                        " the default Agents Ctrl+R path, not this inbox path."
                    ),
                },
                "privacy_checks": privacy,
                "exit": exit_info,
            }
            return run_result
    finally:
        root.cleanup()


def replay_same_title_default(fixture, binaries, size, fixture_corpus):
    start_tokens = [
        "Checkout review · Pi",
        "Checkout review · Claude Code",
        "Release notes",
    ]
    labels_start = [
        "Agenturm command center",
        "T Today",
        "[O History",
        "Tasks",
        "Checkout review · Pi",
        "Checkout review · Claude Code",
        "Release notes",
        "Agent",
        "Ready",
        "N Recorded failures",
    ]
    labels_pi = [
        "Recorded failures",
        "Checkout review · Pi · Selected session",
        "Evidence metadata",
        "Tool failed · shell",
        "Check failed · test",
        "2 recorded matches",
    ]
    labels_claude = [
        "Recorded failures",
        "Checkout review · Claude Code · Selected session",
        "No failures in the remaining retained scope.",
        "0 recorded matches",
        "Collection limit",
    ]
    root, f, extra, run = start_session(
        fixture, "wrong_owner_same_title", "default_agents", size, binaries
    )
    try:
        with run:
            run.driver_ready_overhead_ms = (run.ready - run.started) * 1000
            text, first = run.step(
                "first_useful_paint",
                [],
                start_tokens,
                absent=("Refreshing…",),
                labels=labels_start,
            )
            title_rows = default_title_rows(text)
            inline_owners = [
                owner
                for row in title_rows
                for owner in OWNER_NAMES
                if f"· {owner}" in row
            ]
            first["analysis"] = {
                "same_title_duplicate_rows": len(title_rows),
                "title_rows_with_inline_owner": len(inline_owners),
                "owner_labels_visible": owner_labels_in_screen(text),
                "selected_owner": default_selected_owner(text),
                "title_rows": title_rows,
            }
            first_paint = first_paint_record(
                run,
                first,
                "First settled default Agents screen with both owner-suffixed"
                " 'Checkout review' rows and Release notes visible (no refresh indicator).",
            )
            steps = []
            text, rec = run.step(
                "recorded_failures_pi",
                ["N"],
                [
                    "Recorded failures",
                    "Checkout review · Pi · Selected session",
                    "2 recorded matches",
                    "Check failed · test",
                    "Tool failed · shell",
                ],
                labels=labels_pi,
            )
            pi_failure = failure_screen_analysis(text)
            rec["analysis"] = pi_failure
            steps.append(rec)
            text, rec = run.step(
                "back_to_agents",
                ["\x1b"],
                start_tokens,
                absent=("Refreshing…",),
                labels=labels_start,
            )
            steps.append(rec)
            text, rec = run.step_until(
                "select_second_same_title_run",
                ["j"],
                lambda screen: default_selected_owner(screen) == "Claude Code",
                "Selected row moves from Checkout review · Pi to Checkout review · Claude Code",
                labels=labels_start,
            )
            rec["analysis"] = {"selected_owner": default_selected_owner(text)}
            steps.append(rec)
            text, rec = run.step(
                "recorded_failures_claude_code",
                ["N"],
                [
                    "Recorded failures",
                    "Checkout review · Claude Code · Selected session",
                    "0 recorded matches",
                    "No failures in the remaining retained scope.",
                ],
                labels=labels_claude,
            )
            claude_failure = failure_screen_analysis(text)
            rec["analysis"] = claude_failure
            steps.append(rec)
            text, rec = run.step(
                "back_to_agents",
                ["\x1b"],
                start_tokens,
                absent=("Refreshing…",),
                labels=labels_start,
            )
            steps.append(rec)
            exit_info = finish(run)
            require_clean_exit(exit_info)
            screens = [first["screen"]] + [step["screen"] for step in steps]
            privacy = collect_privacy(
                run, "wrong_owner_same_title", fixture_corpus, extra, screens
            )
            run_result = {
                "scenario": "wrong_owner_same_title",
                "arm": "default_agents",
                "size": f"{size[0]}x{size[1]}",
                "environment": {
                    "AGENTURM_EVIDENCE_INBOX": "unset",
                    "isolated_home": True,
                    "TERM": "xterm-256color",
                },
                "first_useful_paint": first_paint,
                "keys_to_evidence": steps,
                "visible_labels": aggregate_visible_labels([first] + steps),
                "privacy_checks": privacy,
                "wrong_owner_risks": {
                    "start_surface": first["analysis"],
                    "selected_owner_after_j": steps[2]["analysis"]["selected_owner"],
                    "failure_scope": {
                        "Pi": pi_failure,
                        "Claude Code": claude_failure,
                    },
                    "risk_notes": [
                        "Two visible task rows share the title 'Checkout review'; default Agents"
                        " appends '· Pi' / '· Claude Code' inline and shows an Agent column.",
                        "Pressing N scopes Recorded failures to the selected owner: Pi shows"
                        " 2 recorded matches and a failed check/tool; Claude Code shows 0 matches"
                        " and the collection-limit note.",
                        "Both runs share synthetic session id "
                        f"{dj.SHARED_SESSION}; source-scoped CLI failure queries separate them.",
                    ],
                },
                "exit": exit_info,
            }
            return run_result
    finally:
        root.cleanup()


def replay_same_title_inbox(fixture, binaries, size, fixture_corpus):
    start_tokens = [
        "Agenturm · Review",
        "Runs ·",
        "Checkout review",
        "Claude Code",
        "Release notes",
    ]
    labels_start = [
        "Agenturm · Review",
        "Partial history",
        "All 3 · Needs you 0 · Review 3 · Working 0 · Capture 6",
        "Runs ·",
        "Checkout review",
        "Pi · Completed · no check result recorded",
        "Claude Code · Completed · no check result recorded",
        "Release notes",
        "Codex · Completed · no check result recorded",
        "Review",
    ]
    labels_detail = [
        "Run detail · Review",
        "Checkout review",
        "Claude Code",
        "Completed · no check result recorded",
        "Next action  Review the work",
        "Recorded  2026-12-30 09:01:30",
        "Evidence",
        "Outcome · 2026-12-30 09:01:30",
        "Enter activate",
    ]
    labels_exact = [
        "Review · exact turn",
        "Task  Checkout review",
        "Reported state  completed",
        "Checks and edits",
        "Turn completed · No check recorded",
        "Coverage  Recorded turn only",
        "Turn observed  2026-12-30 09:01:30Z",
        "Lifecycle  completed",
        "Recorded at  2026-12-30 09:01:30Z",
    ]
    root, f, extra, run = start_session(
        fixture, "wrong_owner_same_title", "opt_in_inbox", size, binaries
    )
    try:
        with run:
            run.driver_ready_overhead_ms = (run.ready - run.started) * 1000
            text, first = run.step(
                "first_useful_paint",
                [],
                start_tokens,
                labels=labels_start,
            )
            rows = inbox_title_rows(text)
            first["analysis"] = {
                "same_title_duplicate_rows": len(rows),
                "title_rows": rows,
                "owner_labels_visible": owner_labels_in_screen(text),
                "selected_owner": inbox_selected_owner(text),
                "shows_recorded_failure": screen_has(text, "Check failed")
                or screen_has(text, "Tool failed"),
                "needs_you_zero": screen_has(text, "Needs you 0"),
                "completed_no_check_result": screen_has(
                    text, "Completed · no check result recorded"
                ),
            }
            first_paint = first_paint_record(
                run,
                first,
                "First opt-in inbox screen with the 3 runs and owner lines visible.",
            )
            steps = []
            text, rec = run.step_until(
                "select_second_same_title_run",
                ["j"],
                lambda screen: inbox_selected_owner(screen) == "Claude Code",
                "Selected inbox row moves from the Pi Checkout review run to the Claude Code run",
                labels=labels_start,
            )
            rec["analysis"] = {
                "selected_owner": inbox_selected_owner(text),
                "owner_visible_in_selected_pane": screen_has(text, "Claude Code"),
            }
            steps.append(rec)
            text, rec = run.step(
                "open_run_detail",
                ["\r"],
                [
                    "Run detail · Review",
                    "Next action",
                    "Review the work",
                    "Claude Code",
                ],
                labels=labels_detail,
            )
            rec["analysis"] = {
                "detail_owner_visible": screen_has(text, "Claude Code"),
                "failed_check_visible": screen_has(text, "Check failed"),
                "passed_check_visible": screen_has(text, "Check passed"),
                "later_edit_visible": screen_has(text, "File change"),
                "evidence_outcome_visible": screen_has(text, "Outcome ·"),
            }
            steps.append(rec)
            text, rec = run.step(
                "activate_review_work",
                ["\r"],
                ["Review · exact turn", "Task  Checkout review"],
                labels=labels_exact,
            )
            exact_analysis = inbox_exact_turn_analysis(text)
            rec["analysis"] = exact_analysis
            steps.append(rec)
            exit_info = finish(run)
            require_clean_exit(exit_info)
            screens = [first["screen"]] + [step["screen"] for step in steps]
            privacy = collect_privacy(
                run, "wrong_owner_same_title", fixture_corpus, extra, screens
            )
            run_result = {
                "scenario": "wrong_owner_same_title",
                "arm": "opt_in_inbox",
                "size": f"{size[0]}x{size[1]}",
                "environment": {
                    "AGENTURM_EVIDENCE_INBOX": "1",
                    "isolated_home": True,
                    "TERM": "xterm-256color",
                },
                "first_useful_paint": first_paint,
                "keys_to_evidence": steps,
                "visible_labels": aggregate_visible_labels([first] + steps),
                "privacy_checks": privacy,
                "wrong_owner_risks": {
                    "start_surface": first["analysis"],
                    "selected_owner_after_j": steps[0]["analysis"]["selected_owner"],
                    "detail_owner_visible": steps[1]["analysis"]["detail_owner_visible"],
                    "activated_exact_turn": exact_analysis,
                    "risk_notes": [
                        "Two inbox runs repeat the bare title 'Checkout review'; the owner"
                        " provider is on the following line ('Pi · ...' / 'Claude Code · ...'),"
                        " not inline with the title.",
                        "The inbox initially reports 'Needs you 0' and 'Completed · no check"
                        " result recorded' for both Checkout review runs even though the Pi"
                        " source has 2 recorded failure candidates in the CLI failure query.",
                        "After j selects the Claude Code run, Run detail shows 'Claude Code';"
                        " activating 'Review the work' opens 'Review · exact turn' where only"
                        " Task 'Checkout review' remains and no Pi/Claude Code/Codex owner label"
                        " is visible.",
                        "Both runs share synthetic session id "
                        f"{dj.SHARED_SESSION}; source-scoped CLI failure queries separate them.",
                    ],
                },
                "exit": exit_info,
            }
            return run_result
    finally:
        root.cleanup()


def require_clean_exit(exit_info):
    if not exit_info["clean_exit"]:
        raise RuntimeError(f"cockpit did not exit cleanly: {exit_info}")


def replay_case(scenario, arm, size, binaries, fixture):
    if scenario == "review_chronology" and arm == "default_agents":
        return replay_review_default(fixture, binaries, size, fixture)
    if scenario == "review_chronology" and arm == "opt_in_inbox":
        return replay_review_inbox(fixture, binaries, size, fixture)
    if scenario == "wrong_owner_same_title" and arm == "default_agents":
        return replay_same_title_default(fixture, binaries, size, fixture)
    if scenario == "wrong_owner_same_title" and arm == "opt_in_inbox":
        return replay_same_title_inbox(fixture, binaries, size, fixture)
    raise ValueError(f"unknown case {scenario}/{arm}")


def human_results_block():
    return {
        "status": "not_run",
        "participants": 0,
        "human_timings": [],
        "human_answers": 0,
        "note": (
            "No human results were collected. Every timing in this report is automated"
            " PTY wall-clock latency on this host and must never be reported as human"
            " time-to-evidence or human correctness."
        ),
    }


def automated_measurement_block():
    return {
        "kind": TIMING_KIND,
        "is_human_result": False,
        "clock": "time.perf_counter() around audit.terminal PTY driver spawn/wait calls",
        "polling_resolution_ms": 40,
        "includes": (
            "python driver startup for spawn-request timings, cockpit startup, fixture"
            " query/initial screen render, and pyte wait polling"
        ),
        "notes": (
            "Single local run; useful for before/after automated comparison only, not a"
            " statistical benchmark and not human time to evidence. Human stopwatch"
            " measurements are not collected by this script."
        ),
    }


def report_skeleton(base_sha):
    return {
        "schema": SCHEMA,
        "captured_at_utc": datetime.now(UTC).isoformat(timespec="seconds").replace(
            "+00:00", "Z"
        ),
        "baseline": {
            "label": "pinned before-state baseline",
            "git": metadata_git(base_sha),
            "script_path": "scripts/usability/decision_baseline.py",
            "script_sha256": sha256_file(Path(__file__).resolve()),
        },
        "hardware": metadata_hardware(),
        "binary": None,
        "terminals": {
            "sizes": [f"{w}x{h}" for w, h in DEFAULT_SIZES],
            "size_pixels_or_cells": [[w, h] for w, h in DEFAULT_SIZES],
            "emulator": "pyte in-process screen over a real Linux PTY",
            "driver": "crates/applications/agenturm-app/tests/support/cockpit_pty.py",
            "TERM": "xterm-256color",
            "headless": True,
            "note": "Not a desktop terminal, macOS app, tmux or native GUI session.",
        },
        "data_mode": {
            "mode": "synthetic-metadata-only",
            "fixture_corpus": "crates/test-support/fixtures/decision_journeys/journeys.json",
            "fixture_corpus_sha256": None,
            "fixed_time_utc": None,
            "isolated_home": True,
            "isolation": (
                "Each cockpit run gets a new temporary HOME and XDG_*/TMPDIR directories"
                " under it; no real home, provider config, archive, network or tmux socket"
                " is read."
            ),
            "canary_policy": (
                "Synthetic privacy canary must be absent from every recorded screen;"
                " canary is redacted from captured command output if ever present."
            ),
            "human_data": False,
        },
        "fixture_validation": None,
        "measurements": {
            "automated_pty_timings": automated_measurement_block(),
            "human_results": human_results_block(),
        },
        "key_encoding": {
            "input_path": "JSON-lines key op to cockpit_pty.py over a controlling PTY",
            "keys": {
                "\\r": "Enter",
                "\\x1b": "Esc",
                "\\x12": "Ctrl+R",
                "N": "N",
                "j": "j",
                "q": "q",
            },
            "note": "Raw key strings are recorded beside human-readable key labels.",
        },
        "fixtures": {},
        "runs": [],
    }


def check_report_invariants(report, *, allow_empty_runs=False):
    required = {
        "schema",
        "captured_at_utc",
        "baseline",
        "hardware",
        "binary",
        "terminals",
        "data_mode",
        "fixture_validation",
        "measurements",
        "key_encoding",
        "fixtures",
        "runs",
    }
    missing = required - set(report)
    if missing:
        raise ValueError(f"report missing keys: {sorted(missing)}")
    if report["schema"] != SCHEMA:
        raise ValueError("unexpected report schema")
    baseline = report["baseline"]
    for key in ("git", "script_sha256"):
        if key not in baseline:
            raise ValueError(f"baseline missing {key}")
    if not baseline["git"].get("pinned_base_sha"):
        raise ValueError("baseline does not name the pinned base SHA")
    if not baseline["git"].get("head_sha"):
        raise ValueError("baseline does not name the git head SHA")
    binary = report["binary"]
    if not isinstance(binary, dict) or not binary.get("bin_dir"):
        raise ValueError("baseline does not name the binary directory")
    if "agenturm" not in (binary.get("binaries") or {}):
        raise ValueError("baseline does not record the agenturm binary hash")
    if not binary["binaries"]["agenturm"].get("sha256"):
        raise ValueError("baseline does not name the agenturm binary SHA-256")
    if "version" not in binary or "version_command" not in binary:
        raise ValueError("baseline does not record the binary version output")
    hardware = report["hardware"]
    for key in ("platform", "machine", "cpu_model", "logical_cpus"):
        if key not in hardware:
            raise ValueError(f"hardware missing {key}")
    if report["data_mode"].get("mode") != "synthetic-metadata-only":
        raise ValueError("baseline data mode must stay synthetic-metadata-only")
    if not report["data_mode"].get("isolated_home"):
        raise ValueError("baseline must record isolated HOME")
    measurements = report["measurements"]
    if measurements["automated_pty_timings"].get("is_human_result") is not False:
        raise ValueError("automated timings must be marked non-human")
    human = measurements["human_results"]
    if human.get("status") != "not_run" or human.get("participants") != 0:
        raise ValueError("baseline must record human results as not_run with 0 participants")
    if human.get("human_timings"):
        raise ValueError("baseline must not invent human timings")
    if CANARY in json.dumps(report, ensure_ascii=False):
        raise ValueError("privacy canary leaked into baseline report")
    if not allow_empty_runs and not report["runs"]:
        raise ValueError("baseline report has no PTY runs")
    for run in report["runs"]:
        for key in (
            "scenario",
            "arm",
            "size",
            "environment",
            "first_useful_paint",
            "keys_to_evidence",
            "visible_labels",
            "exit",
        ):
            if key not in run:
                raise ValueError(f"run missing {key}")
        if run["first_useful_paint"].get("timing_kind") != TIMING_KIND:
            raise ValueError("first paint timing is not marked automated PTY")
        for step in run["keys_to_evidence"]:
            if step.get("timing_kind") != TIMING_KIND:
                raise ValueError("key step timing is not marked automated PTY")
    return True


def self_check():
    fixture = dj.load_fixture()
    wrong = dj.validate_fixture_corpus(fixture)
    failing = dj.run_failing_controls(fixture)
    if wrong != 55 or failing != 6:
        raise ValueError(
            f"fixture oracle changed: wrong={wrong} failing_controls={failing}"
        )
    samples = {
        "wrapped": "Checks and edits  No check rec\norded",
        "wrapped_phrase": "No check recorded",
        "default_row": "  ›   Checkout review · Claude Code          Claude Code  ◇ Ready       8h ago",
        "inbox_screen": (
            " Agenturm · Review                                               Partial history\n"
            " › Checkout review                                             Review\n"
            "   Pi · Completed · no check result recorded\n"
            "   Checkout review                                             Review\n"
            "   Claude Code · Completed · no check result recorded\n"
        ),
        "empty_failures": (
            "Recorded failures\n"
            "Checkout review · Claude Code · Selected session\n"
            "No failures in the remaining retained scope.\n"
            "0 recorded matches\n"
        ),
    }
    if not screen_has(samples["wrapped"], samples["wrapped_phrase"]):
        raise ValueError("wrapped label match failed")
    bordered = (
        "   Tool             file · started                                    │ Checks and edits  No check recorded in this sco\n"
        "   Lifecycle        completed                                         │                   pe.\n"
    )
    if not screen_has(bordered, "No check recorded in this scope."):
        raise ValueError("bordered pane wrap label match failed")
    if default_selected_owner(samples["default_row"]) != "Claude Code":
        raise ValueError("default selected owner parse failed")
    rows = inbox_title_rows(samples["inbox_screen"])
    if len(rows) != 2 or any(row["owner_inline"] for row in rows):
        raise ValueError("inbox duplicate title row parse failed")
    if inbox_selected_owner(samples["inbox_screen"]) != "Pi":
        raise ValueError("inbox selected owner parse failed")
    failure = failure_screen_analysis(samples["empty_failures"])
    if failure["recorded_matches"] != 0 or not failure["shows_no_failures_message"]:
        raise ValueError("failure screen analysis failed")
    if match_count("2 recorded matches") != 2:
        raise ValueError("match count parse failed")
    if find_raw_leaks("screen has secret-session-id here", ["secret-session-id"]) != [
        "secret-session-id"
    ]:
        raise ValueError("raw reference leak detector failed")
    report = report_skeleton(PINNED_BASE_SHA)
    report["binary"] = {
        "bin_dir": "$BIN_DIR",
        "binaries": {"agenturm": {"path": "$BIN_DIR/agenturm", "sha256": "test", "bytes": 1}},
        "version": "test",
        "version_command": {"command": "$AGENTURM --version", "exit_code": 0, "stdout": "test\n"},
    }
    report["fixture_corpus"] = fixture["contract_version"]
    report["fixture_validation"] = {
        "journeys": len(fixture["journeys"]),
        "wrong_decisions_rejected": wrong,
        "injected_failing_controls_rejected": failing,
    }
    report["data_mode"]["fixture_corpus_sha256"] = sha256_file(dj.FIXTURES)
    report["data_mode"]["fixed_time_utc"] = fixture["fixed_time_utc"]
    check_report_invariants(report, allow_empty_runs=True)
    report["measurements"]["human_results"]["status"] = "completed"
    try:
        check_report_invariants(report, allow_empty_runs=True)
    except ValueError:
        pass
    else:
        raise ValueError("report validator accepted invented human results")
    print(
        "decision_baseline self-check: PASS · "
        f"{len(fixture['journeys'])} journeys, {wrong} wrong decisions rejected, "
        f"{failing} injected failing controls rejected; automated-vs-human, privacy, "
        "label/wrap and wrong-owner parsers verified"
    )


def parse_sizes(values):
    sizes = []
    for value in values or [f"{w}x{h}" for w, h in DEFAULT_SIZES]:
        match = re.fullmatch(r"(\d+)x(\d+)", value)
        if not match:
            raise ValueError(f"size must be WxH, got {value!r}")
        width, height = int(match.group(1)), int(match.group(2))
        if width < 20 or height < 10:
            raise ValueError(f"size too small: {value}")
        sizes.append((width, height))
    return sizes


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--bin-dir", type=Path, help="directory with pinned agenturm and adapters")
    parser.add_argument(
        "--size",
        action="append",
        help="terminal size WxH (repeatable); default 80x24 and 120x30",
    )
    parser.add_argument(
        "--scenario",
        action="append",
        choices=SCENARIOS,
        help="limit to a scenario (repeatable)",
    )
    parser.add_argument(
        "--arm",
        action="append",
        choices=ARMS,
        help="limit to an arm (repeatable)",
    )
    parser.add_argument(
        "--base-sha",
        default=PINNED_BASE_SHA,
        help="pinned source SHA to name and compare Rust sources against",
    )
    parser.add_argument("--output", type=Path, help="write the JSON report to this path")
    parser.add_argument(
        "--self-check",
        action="store_true",
        help="validate fixture oracle, parsers and report invariants without running PTY",
    )
    args = parser.parse_args()

    if args.self_check:
        self_check()
        return

    if args.bin_dir is None:
        parser.error("--bin-dir is required unless --self-check is set")
    try:
        import pyte  # noqa: F401
    except ImportError:
        parser.error(
            "pyte is required for PTY replay; run with "
            "UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B ..."
        )
    sizes = parse_sizes(args.size)
    scenarios = [s for s in SCENARIOS if not args.scenario or s in args.scenario]
    arms = [a for a in ARMS if not args.arm or a in args.arm]

    fixture = dj.load_fixture()
    wrong = dj.validate_fixture_corpus(fixture)
    failing = dj.run_failing_controls(fixture)
    report = report_skeleton(args.base_sha)
    report["binary"] = metadata_binary(args.bin_dir)
    report["terminals"]["sizes"] = [f"{w}x{h}" for w, h in sizes]
    report["terminals"]["size_pixels_or_cells"] = [[w, h] for w, h in sizes]
    report["data_mode"]["fixture_corpus_sha256"] = sha256_file(dj.FIXTURES)
    report["data_mode"]["fixture_corpus_contract_version"] = fixture["contract_version"]
    report["data_mode"]["fixed_time_utc"] = fixture["fixed_time_utc"]
    report["fixture_validation"] = {
        "journeys": len(fixture["journeys"]),
        "wrong_decisions_rejected": wrong,
        "injected_failing_controls_rejected": failing,
    }
    binaries = args.bin_dir.resolve()

    fixtures_report = {}
    for scenario in scenarios:
        fixtures_report[scenario] = capture_fixture_commands(scenario, binaries, fixture)
    report["fixtures"] = fixtures_report

    runs = []
    for scenario in scenarios:
        for arm in arms:
            for size in sizes:
                run = replay_case(scenario, arm, size, binaries, fixture)
                runs.append(run)
    report["runs"] = runs
    report["baseline"]["summary"] = {
        "scenarios": scenarios,
        "arms": arms,
        "sizes": [f"{w}x{h}" for w, h in sizes],
        "run_count": len(runs),
        "automated_only": True,
        "human_results_recorded": False,
    }
    check_report_invariants(report)
    encoded = json.dumps(report, indent=2, ensure_ascii=False)
    check_report_invariants(json.loads(encoded))

    if args.output:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(encoded + "\n", encoding="utf-8")
        git = report["baseline"]["git"]
        binary = report["binary"]
        hardware = report["hardware"]
        print(
            f"decision baseline captured: {len(runs)} PTY runs "
            f"({len(scenarios)} scenarios × {len(arms)} arms × {len(sizes)} sizes)"
        )
        print(
            f"source: head={git['head_sha']} base={git['pinned_base_sha']} "
            f"rust_matches_base={git['rust_sources_match_pinned_base']}"
        )
        print(
            f"binary: {binary['bin_dir']}/agenturm sha256={binary['binaries']['agenturm']['sha256']} "
            f"version={binary['version']!r}"
        )
        print(
            f"hardware: {hardware['platform']} · {hardware['machine']} · "
            f"{hardware['cpu_model']} · {hardware['logical_cpus']} cpus · "
            f"{hardware['memory_gib']} GiB"
        )
        print(
            f"sizes: {', '.join(report['terminals']['sizes'])} · "
            f"data_mode: {report['data_mode']['mode']} · isolated HOME per run"
        )
        print(
            "timings: automated PTY latency only (not human results); "
            f"human_results.status={report['measurements']['human_results']['status']}"
        )
        for run in runs:
            first_ms = run["first_useful_paint"]["automated_ms_from_driver_ready"]
            keys = [step["key_labels"] for step in run["keys_to_evidence"]]
            if run["scenario"] == "review_chronology":
                detail = run["fail_pass_edit"]["review_chronology_visible"] if run[
                    "arm"
                ] == "default_agents" else run["fail_pass_edit"]["exact_turn_visible"]
                evidence = (
                    f"fail={detail['failed_check_visible']} "
                    f"pass={detail['passed_check_visible']} "
                    f"edit={detail['later_edit_visible']}"
                )
            else:
                risk = run["wrong_owner_risks"]
                evidence = (
                    f"same_title_rows={risk['start_surface']['same_title_duplicate_rows']} "
                    f"selected_after_j={risk['selected_owner_after_j']}"
                )
            print(
                f"  {run['size']} {run['scenario']} {run['arm']}: "
                f"first_paint={first_ms}ms keys={keys} {evidence}"
            )
        print(f"written: {args.output}")
    else:
        print(encoded)


if __name__ == "__main__":
    main()
