# Agenturm Rust 0.3.32

## Running agents first

Agents and Home put confirmed running work at the top, ahead of approval
requests and work awaiting review. Stale running reports remain visible in the
roster as last-reported state without appearing under Working.

## Larger OpenCode histories

The OpenCode adapter now reads databases up to 4 GiB on Apple Silicon macOS
and Linux. The previous 1 GiB limit could leave recent OpenCode sessions missing
from the cockpit. The adapter still reads OpenCode history in read-only mode and
keeps the existing limits for recent sessions, WAL size, records, and responses.

Installing this update requires no Agenturm history migration.
