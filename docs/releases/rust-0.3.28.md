# Agenturm Rust 0.3.28

## Roster loading fix

0.3.26 and 0.3.27 could leave the cockpit on "Loading session evidence…" for a long time on startup. The per-session lifecycle fact query in the session catalog carried a correlated newer-turn check that scanned the whole source for every candidate row, so the first (uncached) roster page cost seconds on a moderate store and much more on large histories.

The catalog now fetches each session's eligible lifecycle rows once through the sparse facts index and reduces them in Rust — per-turn maxima and the winning lifecycle candidate come from the same pass, with correction and retirement filtering applied once per row. The exact lifecycle semantics (corrections win, newer turns supersede older ones, equal-time conflicts stay ambiguous) are unchanged and remain pinned by the existing correction tests; new CI regression tests bound the first roster page load on telemetry-heavy history and the crowded session work-log load.

Measured on a 200-session telemetry-heavy store (debug build): first roster page 7044ms → 157ms.

## Upgrade

Quit older cockpits and stop older collectors before starting 0.3.28. Existing histories from Rust 0.3.20 through 0.3.28 use schema 33; no schema migration is required for this release. Confirm the new executable with `agenturm --version` before restarting collection.

Linux x86-64 and ARM64 require glibc 2.39 or newer. The Apple Silicon archive requires macOS 13 or newer.
