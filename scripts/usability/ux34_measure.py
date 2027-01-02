#!/usr/bin/env python3
"""Short UX34 responsiveness and idle-work measurement (synthetic-only).

Reports:
  - 1 cold + 3 warm key-to-visible-frame timings (not human timings, no p95);
  - a 3-second idle CPU/RSS window from /proc for the running cockpit.

Can run against baseline or candidate by passing --binary and expected SHA-256.
Outputs measure.json, measure.md and measure.html under --out; optionally
compares against a baseline measure JSON with --compare-to.

Automated offscreen Linux VTE measurement only; tiny sample, host-load
dependent, not a human latency study and not a p95 claim.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import statistics
import sys
import time
from datetime import UTC, datetime
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

from ux32_review import sha256_file  # noqa: E402
from ux34_validate_fixtures import (  # noqa: E402
    CANARY,
    SCENARIOS,
    SYNTHETIC_LABEL,
    build_fixture,
    summarize_meta,
)
from ux34_validate import (  # noqa: E402
    ValidationSession,
    ensure_agents,
    open_review_from_overview,
    render_html,
    screen_kind,
    select_record,
    wait_agents,
    wait_opened,
)

DEFAULT_OUT = Path(
    "/home/abhishekash/abhi-codes/agentic/agenturm-decision-plan/ux34/candidate"
)
DEFAULT_FIXTURE_ROOT = Path("/tmp/opencode/ux34-measure-fixtures")


def read_cpu_ticks(pid: int) -> int | None:
    try:
        data = Path(f"/proc/{pid}/stat").read_text()
    except OSError:
        return None
    end = data.rfind(")")
    if end < 0:
        return None
    fields = data[end + 2 :].split()
    if len(fields) < 13:
        return None
    return int(fields[11]) + int(fields[12])


def read_rss_kib(pid: int) -> int | None:
    try:
        for line in Path(f"/proc/{pid}/status").read_text().splitlines():
            if line.startswith("VmRSS:"):
                return int(line.split()[1])
    except OSError:
        return None
    return None


def measure_key_to_visible(
    session: ValidationSession,
    key_value: str,
    before: str,
    timeout: float = 4.0,
) -> tuple[float | None, str]:
    start = time.perf_counter()
    session.term.feed_child(key_value.encode("utf-8"))
    deadline = start + timeout
    last = before
    while time.perf_counter() < deadline:
        session.pump(0.004)
        last = session.text()
        if last != before:
            return (time.perf_counter() - start) * 1000.0, last
    return None, last


def render_measure_md(data: dict) -> str:
    lines = [
        f"# UX34 responsiveness / idle measurement — {data['label']}",
        "",
        f"- Binary: `{data['binary']['path']}`",
        f"- SHA-256: `{data['binary']['sha256']}`",
        f"- Measured: {data['created_at']}",
        f"- Synthetic-only fixture: `{data['fixture']['scenario']}` (`{SYNTHETIC_LABEL}`)",
        f"- Fixture SHA-256 metadata: `{data['fixture']['meta_sha256']}`",
        "",
        "## Key-to-visible-frame timing (Enter opens Review/Overview)",
        "",
        f"- Cold (first action after startup): `{data['timing']['cold_ms']}` ms",
        f"- Warm samples (3): `{data['timing']['warm_ms']}` ms",
        f"- Warm range: `{data['timing']['warm_range_ms'][0]}`–`{data['timing']['warm_range_ms'][1]}` ms; "
        f"median `{data['timing']['warm_median_ms']}` ms",
        f"- Method: `{data['timing']['method']}`",
        "",
        "## Idle CPU / RSS (3 x 1 s windows)",
        "",
        f"- Idle CPU % samples: `{data['idle']['cpu_percent_samples']}`; "
        f"range `{data['idle']['cpu_percent_range']}`; mean `{data['idle']['cpu_percent_mean']}`",
        f"- RSS KiB samples (min/median/max): `{data['idle']['rss_kib_min']}` / "
        f"`{data['idle']['rss_kib_median']}` / `{data['idle']['rss_kib_max']}`",
        f"- Method: `{data['idle']['method']}`",
        "",
        "## Limits",
        "",
        "- Automated offscreen Linux VTE; 1 cold + 3 warm samples only; no p95 claim.",
        "- Timings include terminal render and local file-backed synthetic fixture read.",
        "- Idle CPU/RSS sampled from /proc for 3 seconds; host load, binary profile (debug/release) and fixture size affect values.",
        "- Not human timings and not a release-performance certification.",
        "",
    ]
    if data.get("comparison"):
        c = data["comparison"]
        lines.extend(
            [
                "## Baseline comparator",
                "",
                f"- Baseline SHA: `{c.get('baseline_sha256')}`; candidate SHA: `{c.get('candidate_sha256')}`",
                f"- Cold ms: baseline `{c.get('baseline_cold_ms')}` vs candidate `{c.get('candidate_cold_ms')}`",
                f"- Warm median ms: baseline `{c.get('baseline_warm_median_ms')}` vs candidate `{c.get('candidate_warm_median_ms')}`",
                f"- Idle CPU mean %: baseline `{c.get('baseline_idle_cpu_mean')}` vs candidate `{c.get('candidate_idle_cpu_mean')}`",
                f"- Idle RSS max KiB: baseline `{c.get('baseline_rss_max_kib')}` vs candidate `{c.get('candidate_rss_max_kib')}`",
                "",
            ]
        )
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--expected-sha256", required=True)
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT)
    parser.add_argument("--label", default="")
    parser.add_argument("--fixture", choices=SCENARIOS, default="ten-agent-review")
    parser.add_argument("--size", default="120x36")
    parser.add_argument("--fixture-root", type=Path, default=DEFAULT_FIXTURE_ROOT)
    parser.add_argument("--env", action="append", default=[])
    parser.add_argument("--keep-fixtures", action="store_true")
    parser.add_argument("--compare-to", type=Path, default=None)
    parser.add_argument("--overwrite", action="store_true")
    args = parser.parse_args()

    binary = args.binary.resolve()
    if not binary.is_file():
        raise SystemExit(f"binary not found: {binary}")
    bin_dir = binary.parent
    for required in [
        "agenturm-opencode-harness",
        "agenturm-pi-harness",
        "agenturm-plugin-host",
    ]:
        if not (bin_dir / required).is_file():
            raise SystemExit(f"missing fixture sibling binary: {bin_dir / required}")
    actual_sha = sha256_file(binary)
    if actual_sha != args.expected_sha256:
        raise SystemExit(
            f"binary SHA-256 mismatch: got {actual_sha}, expected {args.expected_sha256}"
        )
    import re

    m = re.fullmatch(r"(\d+)x(\d+)", args.size)
    if not m:
        raise SystemExit(f"bad --size {args.size!r}; expected COLSxROWS")
    cols, rows = int(m.group(1)), int(m.group(2))
    extra_env = {}
    for item in args.env:
        if "=" not in item:
            raise SystemExit(f"bad --env {item!r}")
        k, v = item.split("=", 1)
        extra_env[k] = v

    label = args.label.strip() or f"{bin_dir.name}-{actual_sha[:8]}"
    out_root = args.out.resolve()
    out_root.mkdir(parents=True, exist_ok=True)
    fixture_root = args.fixture_root.resolve()
    if fixture_root.exists():
        shutil.rmtree(fixture_root)
    fixture_root.mkdir(parents=True, exist_ok=True)

    now = datetime.now(UTC).replace(microsecond=0)
    fixture_dir = fixture_root / args.fixture
    f, meta, builder_name = build_fixture(args.fixture, fixture_dir, bin_dir, now)
    meta_summary = summarize_meta(args.fixture, builder_name, meta, fixture_dir, f.db)
    meta_dir = out_root / "fixture-metadata"
    meta_dir.mkdir(parents=True, exist_ok=True)
    meta_path = meta_dir / f"measure-{args.fixture}.json"
    meta_path.write_text(json.dumps(meta_summary, indent=2) + "\n")
    titles = meta.get("expected", {}).get("titles") or [meta["title"]]
    primary_title = titles[0]

    session = ValidationSession(
        binary, f.home, f.db, cols, rows, extra_env=extra_env
    )
    session.private_sentinels = [CANARY]
    timing = {}
    idle = {}
    try:
        wait_agents(session, titles, label="measure Agents")
        ensure_agents(session, titles)
        select_record(session, primary_title)
        session.settle(quiet=0.30, timeout=1.5)
        before_cold = session.text()
        cold_ms, cold_text = measure_key_to_visible(session, "\r", before_cold)
        session.settle(quiet=0.25, timeout=1.5)
        # Return to Agents for warm repeats.
        session.key("\x1b")
        time.sleep(0.05)
        try:
            wait_agents(session, titles, timeout=5.0, label="measure return")
        except Exception:
            ensure_agents(session, titles)
        ensure_agents(session, titles)
        select_record(session, primary_title)
        warm = []
        for _ in range(3):
            session.settle(quiet=0.25, timeout=1.2)
            before = session.text()
            sample_ms, _after = measure_key_to_visible(session, "\r", before)
            if sample_ms is not None:
                warm.append(round(sample_ms, 3))
            session.settle(quiet=0.20, timeout=1.2)
            session.key("\x1b")
            time.sleep(0.05)
            try:
                wait_agents(session, titles, timeout=5.0, label="measure return warm")
            except Exception:
                ensure_agents(session, titles)
            ensure_agents(session, titles)
            select_record(session, primary_title)
        timing = {
            "key": "Enter (open selected record)",
            "cold_ms": round(cold_ms, 3) if cold_ms is not None else None,
            "warm_ms": warm,
            "warm_range_ms": [min(warm), max(warm)] if warm else [None, None],
            "warm_median_ms": round(statistics.median(warm), 3) if warm else None,
            "samples_cold": 1,
            "samples_warm": len(warm),
            "method": (
                "time.perf_counter around PTY Enter feed until the first rendered text change; "
                "cold=first action after Agents ready; warm=3 repeats in same process after Esc restore; "
                "4 ms offscreen VTE poll; tiny sample, no p95"
            ),
        }

        # Idle measurement on a fresh Agents screen with no pending keys.
        session.key("\x1b")
        time.sleep(0.05)
        try:
            wait_agents(session, titles, timeout=5.0, label="measure idle agents")
        except Exception:
            ensure_agents(session, titles)
        ensure_agents(session, titles)
        session.settle(quiet=0.35, timeout=1.5)
        pid = session.pid
        clk = os.sysconf("SC_CLK_TCK")
        session.pump(0.4)
        rss_samples = []
        cpu_samples = []
        previous_ticks = read_cpu_ticks(pid)
        previous_time = time.monotonic()
        for _ in range(3):
            time.sleep(1.0)
            session.pump(0.01)
            now_time = time.monotonic()
            ticks = read_cpu_ticks(pid)
            rss = read_rss_kib(pid)
            if rss is not None:
                rss_samples.append(rss)
            if ticks is not None and previous_ticks is not None and now_time > previous_time:
                cpu = ((ticks - previous_ticks) / clk) / (now_time - previous_time) * 100.0
                cpu_samples.append(round(cpu, 3))
            previous_ticks = ticks
            previous_time = now_time
        idle = {
            "duration_s": 3.0,
            "windows": 3,
            "cpu_percent_samples": cpu_samples,
            "cpu_percent_range": [min(cpu_samples), max(cpu_samples)] if cpu_samples else [None, None],
            "cpu_percent_mean": round(statistics.mean(cpu_samples), 3) if cpu_samples else None,
            "rss_kib_samples": rss_samples,
            "rss_kib_min": min(rss_samples) if rss_samples else None,
            "rss_kib_max": max(rss_samples) if rss_samples else None,
            "rss_kib_median": statistics.median(rss_samples) if rss_samples else None,
            "method": (
                "fresh Agents screen settled; /proc/<pid>/stat utime+stime over three 1 s windows; "
                "/proc/<pid>/status VmRSS sampled once per window; 1 process only"
            ),
        }
    finally:
        try:
            session.close()
        except Exception:
            pass
        if not args.keep_fixtures:
            shutil.rmtree(fixture_root, ignore_errors=True)

    data = {
        "task": "UX34 responsiveness/idle measurement",
        "kind": "automated_offscreen_vte_measurement",
        "is_human_result": False,
        "synthetic_only": True,
        "synthetic_label": SYNTHETIC_LABEL,
        "created_at": datetime.now(UTC).isoformat(),
        "label": label,
        "binary": {
            "path": str(binary),
            "sha256": actual_sha,
            "expected_sha256": args.expected_sha256,
        },
        "env": extra_env,
        "fixture": {
            "scenario": args.fixture,
            "title": meta.get("title"),
            "meta_sha256": meta_summary["meta_sha256"],
            "size": f"{cols}x{rows}",
            "builder": builder_name,
        },
        "timing": timing,
        "idle": idle,
        "limits": [
            "1 cold + 3 warm samples only; no p95 or human latency claim.",
            "Automated offscreen Linux VTE measurement; binary profile and host load affect values.",
            "Idle CPU/RSS sampled for 3 s on one process; not a long-run stability measurement.",
        ],
    }
    if args.compare_to and args.compare_to.is_file():
        baseline = json.loads(args.compare_to.read_text())
        data["comparison"] = {
            "baseline_label": baseline.get("label"),
            "baseline_sha256": (baseline.get("binary") or {}).get("sha256"),
            "candidate_sha256": actual_sha,
            "baseline_cold_ms": (baseline.get("timing") or {}).get("cold_ms"),
            "candidate_cold_ms": timing.get("cold_ms"),
            "baseline_warm_median_ms": (baseline.get("timing") or {}).get("warm_median_ms"),
            "candidate_warm_median_ms": timing.get("warm_median_ms"),
            "baseline_idle_cpu_mean": (baseline.get("idle") or {}).get("cpu_percent_mean"),
            "candidate_idle_cpu_mean": idle.get("cpu_percent_mean"),
            "baseline_rss_max_kib": (baseline.get("idle") or {}).get("rss_kib_max"),
            "candidate_rss_max_kib": idle.get("rss_kib_max"),
        }
        (out_root / "measure-comparison.json").write_text(
            json.dumps(data["comparison"], indent=2) + "\n"
        )
    measure_json = out_root / "measure.json"
    measure_json.write_text(json.dumps(data, indent=2) + "\n")
    md = render_measure_md(data)
    measure_md = out_root / "measure.md"
    measure_md.write_text(md)
    measure_html = out_root / "measure.html"
    measure_html.write_text(render_html(md))
    print(f"measure. cold_ms={timing.get('cold_ms')} warm_ms={timing.get('warm_ms')}")
    print(f"idle CPU%={idle.get('cpu_percent_samples')} RSS KiB={idle.get('rss_kib_samples')}")
    print(f"outputs: {measure_json} / {measure_md} / {measure_html}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
