"""Synthetic inputs only. Call seed() in a new, empty scratch directory."""

import hashlib
import http.client
import json
import os
import re
import select
import subprocess
from datetime import UTC, datetime, timedelta
from pathlib import Path

SESSION = "7bbdcf41-b1a6-47c0-ad1e-c12cb81ea903"
TURN = "a44d1f21-17ec-46ad-9dce-2949e884417a"
CALL = "3fbcc24c-b7ba-4212-8b03-d51a7bd8ddc0"
TRACE = "4ba99d4e315cc0ab0be7388137d9e55f"
PI = "harness.pi.84696a53dd5da30d7b963bfa8731a852"
CLAUDE = "harness.claude.5a6724236bd097aae0d0146f496b2c04"
OTLP = "otlp.checkout"
TITLE = "Checkout review · 支払い"
CLIP = "/tmp/pi-clipboard-bce737f5-19c9-4eb8-88b2-364d2bb58c31.png"
CANARY = "fixture-payload-not-for-display"


class Fixture:
    def __init__(self, root, binaries):
        self.home = Path(root)
        if any(self.home.iterdir()):
            raise ValueError("fixture requires a new empty directory")
        self.bin = binaries.resolve()
        self.db = self.home / "history.sqlite"
        self.env = {"PATH": os.defpath, "LANG": "C.UTF-8", "HOME": str(self.home)}

    def cli(self, *args):
        p = subprocess.run(
            [self.bin / "agenturm", *args, "--db", self.db],
            check=False,
            cwd=self.home,
            env=self.env,
            capture_output=True,
            text=True,
            timeout=15,
        )
        if p.returncode:
            raise RuntimeError(f"{args[0]} failed: {p.stderr or p.stdout}")
        return p.stdout

    def data(self, *args):
        return json.loads(self.cli(*args))


def empty_archive(root, binaries):
    f = Fixture(root, binaries)
    (f.home / "blank.jsonl").touch()
    config = f.home / "sources.json"
    config.write_text(
        json.dumps(
            {
                "version": 1,
                "plugin_host": str(f.bin / "agenturm-plugin-host"),
                "sources": [
                    {
                        "source_id": "harness.claude.empty",
                        "plugin_id": "example.rust-claude-harness",
                        "adapter": str(f.bin / "agenturm-claude-harness"),
                        "source_root": "blank.jsonl",
                    }
                ],
            }
        )
    )
    f.cli("collect", "--config", config)
    return f


def configured_harnesses(f, inputs):
    """Write a pinned catalog and configuration for synthetic JSONL sources."""
    catalogs, sources = {}, []
    for provider, label, source_id, rows in inputs:
        path = f.home / (label + ".jsonl")
        path.write_text("".join(json.dumps(row) + "\n" for row in rows))
        plugin = f"example.rust-{provider}-harness"
        binary = f.bin / f"agenturm-{provider}-harness"
        if plugin not in catalogs:
            catalogs[plugin] = {
                "plugin_id": plugin,
                "adapter": str(binary),
                "protocol": 1,
                "sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
                "features": ["source-adapter/1", "configured-root/1"],
                "observation_format": "agenturm-observations/1",
            }
        sources.append({"plugin_id": plugin, "source_root": str(path), "source_id": source_id})
    (f.home / "catalog.json").write_text(json.dumps({"version": 1, "plugins": list(catalogs.values())}))
    config = f.home / "sources.json"
    config.write_text(
        json.dumps(
            {
                "version": 2,
                "plugin_host": str(f.bin / "agenturm-plugin-host"),
                "plugin_catalog": "catalog.json",
                "sources": sources,
            }
        )
    )
    return config


def seed(root, binaries, *, newer_log_owner=None):
    f = Fixture(root, binaries)
    now = datetime.now(UTC)
    start = now - timedelta(minutes=3)
    if start.astimezone().date() != now.astimezone().date():
        start = now  # Keep the Today/review fixture on the cockpit host's local date.

    def stamp(i):
        return (start + timedelta(seconds=i)).isoformat(timespec="milliseconds").replace("+00:00", "Z")

    def msg(i, role, **kwargs):
        return {
            "type": "message",
            "id": TURN if role == "user" else f"message-{i}",
            "timestamp": stamp(i),
            "message": {"role": role, **kwargs},
        }

    def header(session, i):
        return {"type": "session", "id": session, "timestamp": stamp(i)}

    def claude(i, role, **kwargs):
        return {
            "type": role,
            "sessionId": SESSION,
            "uuid": TURN if i == 0 else f"row-{i}",
            "timestamp": stamp(i),
            "message": kwargs,
        }

    sources = []

    def source(provider, label, source_id, rows):
        sources.append((provider, label, source_id, rows))

    source(
        "pi",
        "image-review",
        PI,
        [
            header(SESSION, 0),
            {**msg(3, "user", content="Triage the checkout regression"), "id": "earlier-request"},
            msg(10, "user", content="Inspect the checkout screenshot"),
            msg(
                11,
                "assistant",
                stopReason="toolUse",
                usage={"input": 120, "output": 18},
                content=[{"type": "toolCall", "id": CALL, "name": "read", "arguments": {"path": CLIP}}],
            ),
            msg(12, "toolResult", toolCallId=CALL, toolName="read", isError=False, content=CANARY),
            msg(13, "bashExecution", command="cargo test -p checkout", exitCode=1, cancelled=False),
            msg(14, "bashExecution", command="cargo test -p checkout", exitCode=0, cancelled=False),
            msg(
                15,
                "assistant",
                stopReason="toolUse",
                content=[
                    {
                        "type": "toolCall",
                        "id": "edit-checkout",
                        "name": "edit",
                        "arguments": {"path": "src/checkout.rs", "oldText": CANARY, "newText": "updated"},
                    }
                ],
            ),
            msg(16, "assistant", stopReason="stop", content=[]),
        ],
    )
    source(
        "claude",
        "code-search",
        CLAUDE,
        [
            claude(0, "user", content="Search for the old checkout implementation"),
            claude(
                1,
                "assistant",
                stop_reason="tool_use",
                content=[
                    {
                        "type": "tool_use",
                        "id": CALL,
                        "name": "mcp__github__search_code",
                        "input": {"query": CANARY},
                    }
                ],
            ),
            claude(
                2,
                "user",
                content=[{"type": "tool_result", "tool_use_id": CALL, "is_error": True, "content": CANARY}],
            ),
        ],
    )
    sparse = "81ed3115-26c1-406f-b9dc-fd39ad23f753"
    source("pi", "no-name", "harness.pi.sparse", [header(sparse, -70)])
    artifact = "7db86c4e-0bb0-4da9-a9cd-d173f1390ddf"
    source("pi", "bad-title", "harness.pi.artifact", [header(artifact, -60)])
    f.cli("collect", "--config", configured_harnesses(f, sources))
    for title, src, session, project in [
        (TITLE, PI, SESSION, "payments-web"),
        (TITLE, CLAUDE, SESSION, "payments-api"),
        (CLIP, "harness.pi.artifact", artifact, "receipts"),
    ]:
        path = f.home / project
        path.mkdir()
        task = str(f.data("task", "add", "--title", title, "--workspace", path)["id"])
        f.cli("task", "link", task, "--source-id", src, "--session-id", session)
        if src == PI:
            f.cli(
                "task",
                "brief",
                task,
                "--intent",
                "Explain the checkout regression",
                "--next-action",
                "Check the final edit before release",
            )
            f.cli("task", "decide", task, "--kind", "accepted", "--text", "Keep the validation step")
    telemetry(f, int(start.timestamp()) * 10**9, newer_log_owner=newer_log_owner)
    return f


def telemetry(f, at, *, newer_log_owner=None):
    """Bind a fresh loopback port; send only known synthetic OTLP; reap the receiver."""

    def attr(key, value):
        return {"key": key, "value": {"stringValue": value}}

    owner = [attr("session.id", SESSION)]

    def error_log(session, observed, record_id):
        return {
            "severityNumber": 17,
            "timeUnixNano": str(observed),
            "body": {"stringValue": CANARY},
            "attributes": [attr("session.id", session), attr("observatory.record_id", record_id)],
        }

    logs = [error_log(SESSION, at, "checkout-error")]
    if newer_log_owner is None:
        logs[0]["eventName"] = "agent.activity"
    else:
        logs.append(error_log(newer_log_owner, at + 1_000_000, "newer-checkout-error"))
    spans = [
        {
            "traceId": TRACE,
            "spanId": "16dd22ceecab43c3",
            "name": "checkout.verify",
            "startTimeUnixNano": str(at),
            "endTimeUnixNano": str(at + 17_000_000),
            "attributes": owner,
            "status": {"code": 2},
        }
    ]
    points = [{"timeUnixNano": str(at + i * 1_000_000), "asInt": str(n)} for i, n in enumerate([13, 17])]
    payloads = {
        "traces": {"resourceSpans": [{"scopeSpans": [{"spans": spans}]}]},
        "metrics": {
            "resourceMetrics": [
                {
                    "scopeMetrics": [
                        {
                            "metrics": [
                                {
                                    "name": "checkout.latency",
                                    "description": "Time to confirm checkout",
                                    "unit": "ms",
                                    "gauge": {"dataPoints": points},
                                }
                            ]
                        }
                    ]
                }
            ]
        },
        "logs": {"resourceLogs": [{"scopeLogs": [{"logRecords": logs}]}]},
    }
    p = subprocess.Popen(
        [f.bin / "agenturm", "serve-traces", "--listen", "127.0.0.1:0", "--db", f.db, "--source-id", OTLP],
        stdout=subprocess.PIPE,
        env=f.env,
        cwd=f.home,
        text=True,
    )
    try:
        if not select.select([p.stdout], [], [], 10)[0]:
            raise TimeoutError("receiver did not start")
        port = int(re.search(r"http://127\.0\.0\.1:(\d+)/", p.stdout.readline())[1])
        for signal, payload in payloads.items():
            c = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
            try:
                c.request("POST", "/v1/" + signal, json.dumps(payload), {"Content-Type": "application/json"})
                response = c.getresponse()
                if response.status != 200:
                    raise RuntimeError(f"{signal}: {response.status}: {response.read()!r}")
            finally:
                c.close()
    finally:
        p.terminate()
        try:
            p.wait(timeout=5)
        except subprocess.TimeoutExpired:
            p.kill()
            p.wait()
        p.stdout.close()
    results = f.home / "evals.json"
    results.write_text(
        json.dumps(
            {"results": [{"trace_id": TRACE, "passed": False, "task_id": "checkout-control", "scores": []}]}
        )
    )
    f.cli("import-evals", "--file", results, "--source-id", OTLP)
