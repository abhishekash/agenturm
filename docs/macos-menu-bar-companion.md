# Optional macOS menu bar companion (D-034)

`extras/AgenturmStatus` is an optional, user-launched SwiftUI `MenuBarExtra`
(AgenturmStatus.app) that reports only verified minimal collector freshness and
attention metadata from the D-030B authenticated read-only status interface.
It is outside the Cargo workspace: the ordinary Rust CLI builds and ships
independently, with no Swift toolchain, Apple developer team, certificate,
Apple ID, notarization or App Store dependency.

Full build, configuration, state and checklist details live in
[`extras/AgenturmStatus/README.md`](../extras/AgenturmStatus/README.md).

## Read-only, minimal status boundary

The companion uses only:

- `GET /api/health` with `Authorization: Bearer <token>`
- `GET /api/sessions?limit=1` with the returned `X-Agenturm-History-Binding`
- `POST /v1/history/read` with the documented `native_attention` query
  (`limit: 64`, `include_receiver_clock: true`)

The endpoint must be a literal loopback `http://127.0.0.1:<port>` or
`http://[::1]:<port>` URL; the token file must be an owner-only `0600` regular
non-symlink file containing 64 lowercase hex digits with at most one trailing
newline. It never opens SQLite, reparses logs, starts or duplicates the D-020
collector, sends prompts, acknowledges requests, or writes history. It never
displays or logs session/event/source/turn/worker IDs, prompts, commands, token
bytes or private fields; only counts, session presence and a receiver-clock
latest-activity age are shown.

States stay distinct: **Disconnected** (connection failure/timeout/drop),
**Access denied** (`401`/`403` or envelope `unauthorized`), **History binding
stale** (`409`/`428`, replaced binding/snapshot, or mismatched reply binding),
**Service unavailable** (`503` or envelope `unavailable`), **Invalid response**
(unexpected metadata/HTTP), **Not configured** (bad local config/token file),
**Connected · empty** (successful empty sessions and attention), and
**Connected** (successful non-empty metadata). Refresh re-attaches from
`/api/health` after a stale binding.

## Notifications, polling and lifecycle

Share notification policy with D-026 by **delegation**: the companion is
display-only. It never requests notification permission, sends banners or writes
delivery claims, so D-026's deduplicated owner remains the only alert path and
duplicate alerts cannot be produced.

Polling is bounded and single-flight: 5 s while the menu is open, 30 s idle,
exponential reconnect backoff 2 s → 60 s on failures, suspension on sleep with
an immediate refresh on wake/manual refresh, 5 s per-request I/O budget and a
1 MiB reply cap. Quit cancels the active loopback socket, joins the poller and
closes only the companion's own resources (plus any cockpit launch helper it
spawned); it never signals or changes the collector/service.

The menu offers **Open Cockpit**, **Refresh** and **Quit** (Cmd+O/R/Q). Open
Cockpit starts `agenturm cockpit --endpoint … --token-file …` in Terminal via a
fixed AppleScript with POSIX-quoted argv values; token contents are never part
of the command. Defaults can be overridden with `--endpoint`, `--token-file`,
`--agenturm` or the corresponding `AGENTURM_STATUS_*`/`AGENTURM_COCKPIT_BIN`
environment variables.

## Build, test and sign (local, credential-free)

```sh
# Headless the model/status client tests with a fake loopback HTTP endpoint
extras/AgenturmStatus/scripts/test.sh

# Package and ad-hoc sign build/AgenturmStatus.app (no developer team)
extras/AgenturmStatus/scripts/build-app.sh

# Run the bundle against a D-030B authenticated reader
open extras/AgenturmStatus/build/AgenturmStatus.app --args \
  --endpoint http://127.0.0.1:4318 \
  --token-file /private/tmp/d30b/read-token
```

Manual signing verification: `codesign --force --sign - --timestamp=none
extras/AgenturmStatus/build/AgenturmStatus.app`, then
`codesign --verify --deep --strict --verbose=2 …` and `codesign -dv --verbose=4 …`
must report `Signature=adhoc` and `TeamIdentifier=not set`; `plutil -lint`
checks `Info.plist`. No `DEVELOPMENT_TEAM` is configured.

## Native macOS checklist (manual; currently skipped)

Headless CI verifies compilation, model/status client tests, transport bounds,
polling/backoff/cancellation and ad-hoc bundling; it cannot automate menu bar
or visual GUI behavior. Run on a disposable Apple Silicon GUI user with a
synthetic private root, synthetic token, D-030B reader and D-020 collector:

1. Start the authenticated reader and managed collector; confirm collector
   status is running.
2. Launch the ad-hoc app with explicit args; confirm the menu bar extra appears
   with no Dock window and only verified state/counts/freshness.
3. Exercise empty/valid states, then stop reader (Disconnected), obtain `503`
   (Unavailable), use a wrong token (Access denied 401), change/restore binding
   (Stale binding 409/428 then recovery), and restart reader/collector
   (automatic reconnect).
4. Stop and restart the collector while the companion is open; freshness
   recovers. Quit companion (button and Cmd+Q); confirm its process/connections
   are gone while collector PID/state/history writes are unchanged. Confirm the
   companion never starts, stops or duplicates the collector.
5. Enable D-026 notifications; trigger one synthetic attention request and
   confirm one banner at most with no companion notification/claim duplicate.
6. Check keyboard/VoiceOver focus, accessibility labels, Tab navigation,
   Cmd+O/R/Q behavior (Open Cockpit disabled with explanation when no
   executable). Check light and dark appearance legibility.
7. Confirm `codesign -dv` shows ad-hoc/no team and no Apple credentials are
   requested.

## Recorded validation

- Native macOS CI (temporary workflow branch `macos/D-034-ci`, `macos-15`):
  run <https://github.com/abhishekash/agenturm/actions/runs/49972040718>
  on code commit `f06a144d` — Swift 6.1.2
  (`swiftlang-6.1.2.1.2 clang-1700.0.13.5`), target
  `arm64-apple-macosx15.0`, macOS 15.8.3 (`24H241`), Xcode 16.4.
  - `swift test`: **14 tests, 0 failures** (fake HTTP endpoint auth/denial/
    stale/unavailable/empty/valid, no raw content, token policy, polling
    bounds/backoff, poller suspend/refresh/stop, in-flight socket cancellation,
    cockpit command quoting/no token bytes).
  - `build-app.sh`: release build; `Info.plist: OK`; `AgenturmStatus.app`
    assembled with Mach-O arm64 executable; `codesign --verify --deep --strict`
    valid; `Signature=adhoc`; `TeamIdentifier=not set`; no `DEVELOPMENT_TEAM`.
  - Branch diff vs `5988cc7665108049cb204dd4c7b978c916a51ce9` touched only
    `extras/AgenturmStatus/**` (plus these docs); no Rust/Cargo/workflow
    changes.
- Linux: `cargo check --workspace --locked` passed unchanged
  (`x86_64-unknown-linux-gnu`); no Rust files changed.
- **Skipped/GUI gaps:** the native checklist above, real menu bar/keyboard/
  VoiceOver interaction, light/dark visual inspection, real Notification
  Center/Terminal permission prompts, and the real collector
  running/stopped/restarted GUI pass were not executed headlessly and are not
  claimed as passes.
