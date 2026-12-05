# Install Agenturm

Agenturm 0.3.20 is a native Rust application. The installer detects your system,
fetches the matching release, verifies its pinned SHA-256, and installs the
`agenturm` command. No compiler or runtime is required.

## Supported systems

- Apple Silicon Mac (`arm64`) running macOS 13 or newer.
- Linux (`x86_64` or `aarch64`) with glibc 2.39 or newer.

Intel Macs and Rosetta are not supported.

## Install with curl

```sh
curl -fsSL https://raw.githubusercontent.com/abhishekash/agenturm/main/scripts/install-rust-bootstrap.sh | bash
agenturm
```

To update, run the same `curl` command again. The installer preserves an
existing launcher as a timestamped backup before installing Agenturm. Its
default binary directory is `~/.local/bin`; add that directory to `PATH` if
your shell cannot find `agenturm`. Set `AGENTURM_INSTALL_DIR` and
`AGENTURM_BIN_DIR` to choose custom install directories.

## Install with Homebrew

```sh
brew install abhishekash/tap/agenturm
agenturm
```

Update with `brew upgrade agenturm`.

## Next steps

Keep your coding agents open and run `agenturm` in another terminal. It
discovers supported local Codex, Claude Code, OpenCode, Pi, and Kiro records.
See the [usage guide](usage.md) or [privacy notes](privacy.md).

## Prompt history on Linux

Open an agent and choose Prompts (or press P from the agent list). The latest request opens automatically; use [ and ] to browse. Local prompt reading has no enable step, display timeout or acknowledgement, even if content access was revoked earlier. Tool payload permissions remain separate. See [local prompt history and privacy boundaries](default-prompt-history.html).

## Upgrading to 0.3.20

Quit older cockpits and stop older collectors. Before opening history with a new writer, use the old executable to back up the workspace (choose a new destination):

```sh
agenturm backup --db /absolute/path/to/history.sqlite --bundle /absolute/path/to/new-backup
```

The first 0.3.20 writer upgrades history from schema 32 to 33. Versions 0.3.18 and 0.3.19 used schema 32, and upgrading from stock 0.3.17 migrates schema 30 to 33. The old binary cannot open the upgraded database. To go back, restore the pre-upgrade bundle to a new directory rather than pointing the old writer at the upgraded store. If you pinned embedded collection through a `sources.json` file beside the database, use `live-sources.json` for that selection.

Confirm `agenturm --version` reports `agenturm 0.3.20`, then start a new cockpit. See the [0.3.20 release notes](releases/rust-0.3.20.html) for logical task names, native recency and the faster trace pages.
