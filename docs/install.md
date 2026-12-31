# Install Agenturm

Agenturm is a native Rust application. The curl installer detects your system,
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

## Prompt history

On Linux and macOS, open an agent and choose Prompts (or press P from the agent list). The latest request opens automatically; use [ and ] to browse. Local prompt reading has no enable step, display timeout or acknowledgement, even if content access was revoked earlier. Tool payload permissions remain separate. See [local prompt history and privacy boundaries](default-prompt-history.html).

## Upgrading to 0.3.33

Quit older cockpits and stop older collectors before running the curl
installer again. Confirm `agenturm --version` reports `agenturm 0.3.33`, then
start a new cockpit. Existing 0.3.30, 0.3.31 and 0.3.32 histories need no
migration. See the [0.3.33 release notes](releases/rust-0.3.33.html) for the
decision-first Home, progressive startup, live refresh and failure-triage
changes.

## Compatibility with older histories

Quit older cockpits and stop older collectors before replacing the executable. Existing 0.3.29 histories use schema 35; this release keeps schema 35. On first writable open, a history created before generic configured-provider content support has its content-grant table constraint rebuilt in place to admit `generic.user_text`, preserving existing grant rows; no history rows are migrated and read-only opens never rewrite the file. Older binaries that predate schema 35 cannot open that store, and binaries predating this constraint rebuild cannot grant generic content on the upgraded store; keep a backup if you need to roll back across that boundary. See the [H01 compatibility notes](reviews/v2-h01-compatibility.html).
