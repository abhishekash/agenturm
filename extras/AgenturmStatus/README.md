# Agenturm Status — optional macOS menu bar companion (D-034)

A user-launched SwiftUI menu bar extra that shows only verified minimal
freshness and attention metadata from the D-030B authenticated read-only status
interface. It is **optional and isolated**: the Rust/Cargo workspace does not
build, test, or ship Swift, and the ordinary `agenturm` CLI continues to build
and ship independently.

## Boundary

- Reads only:
  - `GET /api/health`
  - `GET /api/sessions?limit=1`
  - `POST /v1/history/read` with the documented `native_attention` metadata query
- Endpoint must be a literal loopback `http://127.0.0.1:<port>` or
  `http://[::1]:<port>` URL. A bearer token file must be an owner-only `0600`
  regular non-symlink file containing 64 lowercase hex digits (optional single
  trailing newline), matching D-030A/D-030B.
- Never opens SQLite, reparses logs, starts/stops/duplicates the D-020
  collector, sends prompts, acknowledges attention, or writes history.
- Never displays or logs session IDs, event IDs, source IDs, turn/worker IDs,
  prompts, commands, token bytes or private payloads. Only counts, presence,
  and a receiver-clock-derived latest-activity age are kept.
- **Notification policy is shared with D-026 by delegation:** the companion is
  display-only and never sends banners, requests notification permission, or
  writes delivery claims. D-026 remains the sole notification owner and its
  deduplicated delivery ledger prevents duplicate alerts.
- Quitting closes only the companion's own sockets/timers (and any cockpit
  launch helper it spawned); it never signals or changes the collector or
  service.

## States

| State | Trigger | Displayed meaning |
| --- | --- | --- |
| Disconnected | loopback connection failure, timeout or dropped connection | cannot reach the status endpoint |
| Denied | `401`/`403` or envelope `unauthorized` | status bearer token rejected |
| Stale binding | `409`/`428`, envelope `history_replaced`/`snapshot_replaced`/`expired_snapshot`, or changed binding in a reply | refresh re-attaches from `/api/health` |
| Unavailable | `503` or envelope `unavailable` | broker reports history unavailable |
| Invalid response | unexpected HTTP status, malformed/oversized/unknown metadata | status endpoint returned unexpected metadata |
| Not configured | invalid endpoint/arguments or bad token file | local configuration needs correction |
| Empty | all three calls succeeded with no sessions and no pending attention | connected, empty |
| Ready | all three calls succeeded with retained sessions or pending attention | connected; counts and latest activity only |

Polling is bounded: 5 s while the menu is open, 30 s while idle, exponential
reconnect backoff from 2 s to 60 s on failures, suspended on sleep/wake with an
immediate refresh on wake/manual refresh. Requests are single-flight with a
5 s per-request transport budget and a 1 MiB response cap. Each connection is
one request and closes immediately.

## Configuration and launch

```sh
AgenturmStatus \
  [--endpoint http://127.0.0.1:4318] \
  [--token-file ~/.config/agenturm/read-token] \
  [--agenturm /path/to/agenturm]
```

Environment fallbacks: `AGENTURM_STATUS_ENDPOINT`,
`AGENTURM_STATUS_TOKEN_FILE`, `AGENTURM_COCKPIT_BIN`. Without `--agenturm`,
the companion looks in `/opt/homebrew/bin`, `/usr/local/bin`, `~/.cargo/bin`
and `~/.local/bin`; Open Cockpit is disabled if no executable is found.

Start the authenticated reader per `docs/macos-local-broker.md`, for example:

```sh
agenturm broker serve-history \
  --broker-config /private/tmp/d30b/broker.json \
  --listen 127.0.0.1:4318 \
  --token-file /private/tmp/d30b/read-token
```

`Open Cockpit` launches `agenturm cockpit --endpoint … --token-file …` in
Terminal via a fixed AppleScript whose dynamic command is passed as argv with
POSIX-quoted path/endpoint arguments; token contents are never passed.

## Build, test and signing (macOS 13+)

No Apple Developer team, certificate, Apple ID, provisioning profile,
notarization or App Store dependency is used. The app is ad-hoc signed with
`codesign --sign -`.

```sh
# Headless unit tests (fake loopback HTTP endpoint, no GUI)
extras/AgenturmStatus/scripts/test.sh

# Release build, app bundle assembly, plist lint, ad-hoc sign and verify
extras/AgenturmStatus/scripts/build-app.sh

# Launch the local bundle with explicit configuration
open extras/AgenturmStatus/build/AgenturmStatus.app --args \
  --endpoint http://127.0.0.1:4318 \
  --token-file /private/tmp/d30b/read-token
```

Manual equivalent of the build/sign steps:

```sh
swift build --package-path extras/AgenturmStatus -c release --product AgenturmStatus
# copy the executable + Resources/Info.plist into build/AgenturmStatus.app/Contents/...
plutil -lint extras/AgenturmStatus/build/AgenturmStatus.app/Contents/Info.plist
codesign --force --sign - --timestamp=none extras/AgenturmStatus/build/AgenturmStatus.app
codesign --verify --deep --strict --verbose=2 extras/AgenturmStatus/build/AgenturmStatus.app
codesign -dv --verbose=4 extras/AgenturmStatus/build/AgenturmStatus.app 2>&1 | grep -E 'Signature=adhoc|TeamIdentifier=not set'
```

The scripts print `swift --version`, `sw_vers`, compile/test output, plist
validation, signing details and the bundle layout. `build/` and `.build/` are
ignored.

## Headless tests

`swift test --package-path extras/AgenturmStatus` runs 14 XCTest cases covering:

- fake loopback HTTP endpoint: valid/empty states, `401` denial at each stage
  and in the reply envelope, `409`/`428`/replaced binding, `503`/unavailable,
  dropped connection vs malformed response, token-file denial without network
  access;
- request shape: only the three documented endpoints, bearer header, history
  binding header, exact `native_attention` frame with `limit: 64` and
  `include_receiver_clock: true`;
- no private fields or token bytes in model/display strings;
- owner-only `0600` regular-file token policy and rejection of symlinks,
  uppercase/malformed contents and group/other permissions;
- polling cadence/backoff bounds, suspension, manual refresh, single-flight
  stop and cancellation of an in-flight socket for quit cleanup;
- endpoint/config parsing and POSIX quoting of `Open Cockpit` arguments
  without token contents.

## Native macOS GUI checklist (must run on a Mac GUI session)

The CI run is headless and does **not** automate menu bar interaction, visual
appearance, or real notification/Terminal prompts. Treat those as skipped
until checked manually on an Apple Silicon GUI user:

1. Use a disposable macOS user and synthetic private root/token. Start the
   D-030B reader above and a D-020 managed collector
   (`agenturm service install --config <synthetic.json> --db <private-db>`);
   confirm `agenturm service status` is running.
2. Build with `scripts/build-app.sh`; launch with explicit `--endpoint`,
   `--token-file` and `--agenturm`. Verify the menu bar extra appears without
   a normal Dock window (LSUIElement) and only shows verified counts/freshness.
3. State checks: empty read; valid synthetic sessions/attention counts;
   stop the reader -> Disconnected; stop/create `503` history state ->
   Unavailable; launch with wrong token or replace token -> Access denied
   (`401`); change/restore history binding -> Stale binding (`409`/`428`) then
   Refresh recovers; restart reader/collector -> recovery without relaunch.
4. Collector lifecycle: while companion is open, stop collector -> history
   stops updating; restart collector -> freshness/counts recover. Quit the
   companion from the menu (button and Cmd+Q); verify the companion process is
   gone, its status connections are closed, and the collector PID/state and
   history writes are unchanged. Repeat with collector stopped/restarted and
   confirm the companion never starts/stops/duplicates it.
5. Notifications: enable D-026 desktop notifications and create one synthetic
   attention request. Verify at most one D-026 banner appears and the
   companion never sends a notification or creates duplicate claims.
6. Keyboard/a11y: focus menu with keyboard/VoiceOver, Tab through controls,
   verify accessibility labels; Cmd+O opens cockpit when configured and is
   disabled with an explanatory message otherwise; Cmd+R refreshes; Cmd+Q
   quits.
7. Appearance: switch Light/Dark while menu is open; verify text, icons and
   native controls remain legible (system colors only).
8. Signing: `codesign -dv --verbose=4` shows `Signature=adhoc` and
   `TeamIdentifier=not set`; no developer team or Apple credentials required.

## Recorded validation

- CI (temporary branch `macos/D-034-ci`, workflow dispatched from
  `macos-15-arm64`): run
  <https://github.com/abhishekash/agenturm/actions/runs/49972040718>,
  code commit `f06a144d`.
  - Swift 6.1.2 (`swiftlang-6.1.2.1.2 clang-1700.0.13.5`), target
    `arm64-apple-macosx15.0`, macOS 15.8.3 (`24H241`), Xcode 16.4.
  - `scripts/test.sh`: 14 tests, 0 failures.
  - `scripts/build-app.sh`: release build, `Info.plist: OK`, app bundle built,
    `codesign --verify --deep --strict` valid on disk, `Signature=adhoc`,
    `TeamIdentifier=not set`, Mach-O arm64 executable, no `DEVELOPMENT_TEAM`.
  - Confirmed branch diff vs integrated main
    `5988cc7665108049cb204dd4c7b978c916a51ce9` touched only
    `extras/AgenturmStatus/**` (and later the D-034 docs); no
    `Cargo.toml`/`Cargo.lock`/`crates/`/workflow changes in the merged branch.
- Linux: `cargo check --workspace --locked` passed unchanged on
  `x86_64-unknown-linux-gnu`; no Rust files changed.
- **Not run / skipped:** native GUI interaction checklist above, real
  Notification Center/Terminal permission prompts, visual light/dark
  inspection, and a real native collector running/stopped/restarted GUI pass.
  CI headless results do not prove those GUI behaviors.
