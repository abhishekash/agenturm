# Agenturm Rust 0.3.30

## Native Apple Silicon macOS qualification

This release makes the native macOS experience a first-class part of Agenturm. Apple Silicon macOS 13 or newer is qualified across collection, the cockpit roster, prompt and private-content grants, investigations and saved tasks, Git/worktree context, MCP and extension inventory, the launchd-managed collector, process and host measurements, clipboard reading, local attention notifications, terminal workflows and signal recovery, trace review, the peer-verified local broker and remote history, backups and recovery, and the curl/Homebrew installation routes.

No Apple Developer account, Developer ID certificate, notarization, App Store dependency or paid credential is required. macOS archives remain locally ad-hoc signed with unsigned and not notarized package metadata and the existing Gatekeeper guidance.

## Cockpit responsiveness

The macOS cockpit terminal path uses a compact frame backend, header/footer-first frame ordering, validated prompt configuration reuse and bounded prompt polling. Prompt lists, local prompt text, the back transition, selection movement and the warm roster meet the repository latency budgets in native release-mode runs.

The benchmark also verifies exact collector drains, bounded open descriptors and recovery after process suspension (`SIGSTOP`/`SIGCONT`, a proxy rather than OS sleep), with separate deterministic lifecycle tests covering sleep, wake, rotation and source recovery.

## Installers and release automation

- The direct-download macOS installer validates checksums, bundle layout, adapters, metadata, architecture and version before changing the installed files, and supports safe upgrade, repeat install, rollback and uninstall while retaining history and configuration.
- The release verifier now uses portable `sed` rewriting so its packaging checks run on macOS as well as Linux.
- GitHub Release tag workflows build and qualify the macOS arm64, Linux x86-64 and Linux arm64 archives, assemble a draft release with the exact qualified bytes, and update the Homebrew tap only after an authorized published release with the configured tap token.
- The optional SwiftUI menu-bar status companion under `extras/AgenturmStatus` is qualified separately and requires no Apple developer credentials.

## Upgrade

See the [installation and upgrade guide](../install.html). Existing 0.3.29 histories use schema 35; 0.3.30 keeps schema 35, so no history migration is required. Quit older cockpits and collectors, replace the executable, and confirm `agenturm --version` reports `agenturm 0.3.30` before starting a new cockpit.
