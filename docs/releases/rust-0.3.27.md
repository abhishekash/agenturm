# Agenturm Rust 0.3.27

## Command detail from the work log

Press **C** in the Work log to reveal the verified recorded command invocation for the selected Codex shell operation. The reveal goes through the existing content grant: only the exact retained invocation occurrence can open, worker occurrences keep their exact worker selector, and the screened, bounded invocation is shown only after native verification. Operations without that proof — including the result row on its own — stay an honest unavailable; no other operation's detail is ever substituted.

Session work-log pages also filter retained history to work evidence before the page limit. A newest page full of usage, cost, metric, host or trace records can no longer crowd the agent's actual work out of the bounded page, and older paging continues through the projected work rows.

## Upgrade

Quit older cockpits and stop older collectors before starting 0.3.27. Existing histories from Rust 0.3.20 through 0.3.27 use schema 33; no schema migration is required for this release. Confirm the new executable with `agenturm --version` before restarting collection.

Linux x86-64 and ARM64 require glibc 2.39 or newer. The Apple Silicon archive requires macOS 13 or newer.
