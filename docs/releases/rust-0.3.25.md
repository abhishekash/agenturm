# Agenturm Rust 0.3.25

## Recent backfill and unlimited history

Agenturm backfills the latest 10 native sessions per runtime whose update time is within 48 hours. OpenCode publishes session state and relationships before reading details. Open Activity to follow the current phase and press C from the Activity table to cancel a running backfill.

Older and out-of-cap sessions remain readable in History where Agenturm already holds evidence. There is no older-backfill override. Managed collection retains evidence indefinitely and reads native sources without modifying them. The upgrade keeps previously applied retention cutoffs.

## Upgrade

Quit older cockpits and stop older collectors before starting 0.3.25. Existing histories from Rust 0.3.20 through 0.3.25 use schema 33. Confirm the new executable with `agenturm --version` before restarting collection.

Linux x86-64 and ARM64 require glibc 2.39 or newer. The Apple Silicon archive requires macOS 13 or newer.
