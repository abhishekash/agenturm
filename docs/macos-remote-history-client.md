# Portable read-only remote history client (D-030A)

D-030A separates the read-only protocol v1 history client from the Linux broker
and storage service so macOS can authenticate and read a remote receiver
without starting a local broker or opening local history.

## Client boundary

- `crates/applications/agenturm-app/src/remote_history/client/` is portable:
  - `protocol.rs` defines the v1 request/reply frames and read-failure codes.
  - `transport.rs` owns the bounded loopback HTTP exchange and error mapping.
  - `token.rs` enforces the owner-only regular-file bearer token policy.
  - `workspace.rs` creates the private receiver workspace marker.
  - `mod.rs` implements `RemoteStore` and the cockpit attach path.
- The client subtree does not import `NativeStore`, `agenturm-storage-service`,
  `broker_cli`, `WatchSignalRegistrations` or the Linux broker server code.
- `remote_history.rs` keeps the Linux `broker serve-history` server, HTTP GET
  API and Python legacy receiver behind `cfg(target_os = "linux")`. The shared
  protocol version is `VERSION = 1`.
- `remote_review.rs` exposes endpoint-backed `agenturm review` on Linux and
  macOS. The Python legacy review remains Linux-only and is rejected on macOS.
- `lib.rs`/`main.rs` route `cockpit --endpoint` and `review --endpoint` to the
  portable client on Linux and macOS.

## Preserved policy

- Endpoint must be a literal loopback HTTP socket with an explicit nonzero
  port; `--db` and other local history paths are rejected.
- A bearer token file must be an owner-only regular file (no symlink, no group
  or other access) containing 64 lowercase hex digits with at most one trailing
  newline.
- Requests and replies use protocol v1 framing, bounded body sizes, 5-second
  I/O budget, and `deny_unknown_fields` deserialization.
- Attach pins the receiver's `history_identity` read binding. Requests carry
  the full binding; a changed logical identity or read incarnation fails the
  read instead of falling back to local history.
- `RemoteStore` reports no local host data, disables private capture and
  rejects writes. Host reads are only forwarded to a receiver and surface the
  receiver's `host_history_disabled` denial unless it opted in.

## Protocol fixture and interoperability cases

The disposable loopback fixture lives in
`crates/applications/agenturm-app/src/remote_history/client/fixture.rs`. It
accepts one bounded `POST /v1/history/read` connection at a time, checks the
loopback host and bearer token, parses the v1 request frame, and returns
scripted JSON, malformed, oversized, partial or dropped responses.

Exercised interoperability cases (portable unit tests in
`remote_history/client/tests.rs`):

1. Attach with a valid token file and v1 identity reply.
2. Roster read with pinned snapshot and both pages of cursor pagination.
3. Projected observation read with pinned snapshot.
4. Same-incarnation and changed-logical-identity stale binding failures, plus
   new attach identity binding.
5. Invalid token, wrong token, malformed JSON, missing content type, oversized
   reply, incompatible protocol version and invalid reply identity.
6. Receiver-denied read (`unauthorized`) and host history disabled.
7. Dropped response, incomplete body, reconnect on the next request, and a
   fresh attach with the same identity.
8. Slow reply bounded by the existing 5-second I/O budget.
9. Remote Store has no local host metrics, no private capture and no writes.
10. End-to-end `review --endpoint` against the fixture without local history.
11. On Linux, the portable client frames are accepted by the existing broker
    `handle` path backed by `agenturm-storage-service` types
    (`broker_compatibility_tests`).

D-030B can implement the Darwin broker transport and server wiring against this
wire contract without changing the client subtree. Keep the protocol v1 frame
shapes, read-binding identity rules, token-file policy, bounds and error codes
compatible with the fixture cases above.
