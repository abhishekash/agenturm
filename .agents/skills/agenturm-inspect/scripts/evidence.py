#!/usr/bin/env python3
"""Read a bounded page of metadata via Agenturm's public CLI. No SQLite or TUI access."""

import argparse
import json
import subprocess
import sys
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default="agenturm", help="trusted local Agenturm executable")
    parser.add_argument("--db", required=True, type=Path, help="explicit existing history archive")
    sub = parser.add_subparsers(dest="mode", required=True)
    roster = sub.add_parser("roster")
    roster.add_argument("--limit", type=int, choices=range(1, 257), metavar="1..256", default=32)
    evidence = sub.add_parser("evidence")
    evidence.add_argument("--source", required=True)
    evidence.add_argument("--session", required=True)
    evidence.add_argument("--snapshot", required=True, help="snapshot_id from roster in the same archive")
    evidence.add_argument("--limit", type=int, choices=range(1, 257), metavar="1..256", default=32)
    evidence.add_argument(
        "--before", type=json.loads, help="next_before JSON from the preceding evidence page"
    )
    args = parser.parse_args()
    if not args.db.is_file():
        parser.error("supply an existing archive; discovery is never started")
    archive = args.db.resolve()
    stat = archive.stat()
    # Local cursor guard, not a portable identity or authorization token. A
    # byte-identical backup can legitimately have the same source and watermark.
    local_file = f"{stat.st_dev}:{stat.st_ino}"
    flags = ["--db", str(archive), "--limit", str(args.limit)]

    def run(*command):
        p = subprocess.run([args.binary, *command, *flags], stdout=subprocess.PIPE, timeout=20, check=True)
        return json.loads(p.stdout)

    if args.mode == "roster":
        result = run("cockpit", "--once", "--json")
        if result["format"] != "agenturm-summary/1":
            raise ValueError("unrecognized roster format")
    else:
        flags.extend(
            ["--harness-id", args.source, "--session-id", args.session, "--snapshot-id", args.snapshot]
        )
        if args.before is not None:
            cursor = args.before
            if cursor["local_file"] != local_file:
                raise ValueError("cursor belongs to a different archive file")
            if (cursor["harness_id"], cursor["session_id"], str(cursor["snapshot_id"])) != (
                args.source,
                args.session,
                args.snapshot,
            ):
                raise ValueError("cursor owner or snapshot does not match selection")
            for key, flag in [
                ("observed_at_unix_ns", "timestamp-ns"),
                ("harness_id", "harness-id"),
                ("event_id", "event-id"),
                ("revision", "revision"),
            ]:
                flags.extend(["--before-" + flag, str(cursor[key])])
        page = run("query")
        events = []
        for row in page["observations"]:
            owner = row["identity"]
            if (
                row["harness_id"] != args.source
                or owner["session_id"] != args.session
                or owner["scope"] != "session"
            ):
                raise ValueError("query returned an event outside the requested owner")
            fact = row["observation"]
            # A deliberately small projection. Never forward prompt bodies, command
            # arguments, permission targets, file paths, log bodies or arbitrary fields.
            public = {
                k: fact[k]
                for k in (
                    "kind",
                    "category",
                    "state",
                    "result",
                    "tool",
                    "server",
                    "method",
                    "duration_ns",
                    "status",
                    "role",
                    "files",
                    "added",
                    "updated",
                    "deleted",
                    "moved",
                    "reported_error",
                    "decision",
                    "request_kind",
                    "scope",
                    "relationship_kind",
                    "parent_session_id",
                    "child_worker_id",
                    "request_id",
                    "origin",
                    "target_source_id",
                    "target_operation_id",
                    "trace_id",
                    "span_id",
                    "parent_span_id",
                    "input_tokens",
                    "output_tokens",
                    "total_tokens",
                    "cache_read_tokens",
                    "cache_write_tokens",
                    "severity",
                    "code",
                )
                if k in fact
            }
            if fact["kind"] in ("tool", "mcp_call"):
                public.setdefault("tool", None)  # a category is not a native tool name
                public["target"] = None  # this projection does not read call arguments
            ref = {k: row[k] for k in ("harness_id", "event_id", "revision")}
            ref.update(owner)
            events.append({"ref": ref, "observed_at_unix_ns": row["observed_at_unix_ns"], "fact": public})
        before = page["next_before"]
        if before is not None:
            before = {**before, "session_id": args.session, "local_file": local_file}
        result = {
            "format": "agenturm-skill-evidence/1",
            "snapshot_id": args.snapshot,
            "harness_id": args.source,
            "session_id": args.session,
            "events": events,
            "has_more": page["has_more"],
            "next_before": before,
        }
    after = archive.stat()
    if (after.st_dev, after.st_ino) != (stat.st_dev, stat.st_ino):
        raise ValueError("archive file was replaced; start from the roster again")
    print(json.dumps(result, ensure_ascii=True))


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
        sys.exit(f"Cannot read the selected history: {error}")
