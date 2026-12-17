# Peer-verified local broker and remote interoperability (D-030B)

D-030B makes the native storage service and local broker usable on macOS while
preserving the Linux deployment model, the portable protocol v1 history client
from D-030A, the D-015 writer lease, D-016 scoped private content and D-029
telemetry capture. Authentication is local OS peer identity only. No Apple
developer signing, certificate, notarization or cloud credential is used or
required.

## Peer authentication and role model

| Boundary | Linux | macOS |
| --- | --- | --- |
| Kernel peer credentials | `getsockopt(SO_PEERCRED)` returns PID, UID and GID | `getpeereid` returns effective UID and GID |
| Service/client accounts | Distinct non-root service and client identities; one role per peer UID | Same-user local broker is allowed (both non-root) and distinct unprivileged accounts still work |
| Remote service identity check | Client checks kernel peer UID/GID before sending request bytes | Same; a configured service UID/GID that does not match the kernel peer is denied before any bytes are sent |
| Unavailable credential data | Incomplete/invalid credentials are denied | A failed `getpeereid` call is denied. Darwin does not provide a peer PID through `getpeereid`; `PeerCredentials::pid()` is `0` and `has_pid()` is `false`. Peer PID is not an authentication requirement, and no self-reported ID is trusted. |
| Unknown or foreign peer | Denied before request parsing or storage access | Denied before request parsing or storage access |
| Role selection | Exactly one configured role must match | Matching roles are restricted to those configured for the kernel-verified UID/GID. If an operator explicitly assigns several roles to the same macOS user, the service uses the union of only those configured roles; unconfigured roles remain unauthorized. |

The native transport still verifies the peer before allocating or reading the
frame body. Role-specific operation checks remain in the storage service: a
collector cannot call reader-only metadata/private operations unless the reader
role is configured for that identity, and grant administration, retention,
backup, pruning and integrity require the grant-administrator or maintenance
role. On macOS a per-user broker is typically started with the current UID/GID
as `--client-uid/--client-gid`; `--native-reader`, `--native-grant-admin` and
`--native-maintenance` may grant additional roles to that same verified user.
Linux continues to reject same-UID clients and duplicate role UIDs.

The client pins its expected loopback endpoint, receiver ID, service UID and
service GID in the broker configuration. It authenticates the server by kernel
peer credentials before sending any request or private content. Request
payloads never select a database path, role, socket path or private source
path.

## Socket, path and lifetime protections

- Native endpoint name: `agenturm-native-storage-v1.sock`; v1 probe endpoint:
  `agenturm-storage-v1.sock`.
- Data, transport and backup roots must be canonical absolute directories with
  no symlink or group/world-writable ancestors (root-owned sticky ancestors are
  allowed). Data and backup roots are private `0700`; transport is service-owned
  `2710` with the client group; socket is `0660`; database, lock, backup and
  private sidecars are `0600`. On macOS use the canonical path (for example
  `/private/tmp/...`, not `/tmp/...`).
- The service holds an exclusive instance lock for its lifetime and opens the
  native history through the D-015 cooperative writer lease. A competing
  service instance or competing writer is rejected; independent read-only opens
  still work.
- Only the service's own socket inode is removed on exit. A stale native socket
  is reclaimed only if it is still the verified service-owned socket inode and
  a probe connection fails with `ECONNREFUSED`. A regular file, symlink,
  foreign listener, wrong mode/owner or replacement pathname is left untouched
  and startup/shutdown refuses to unlink it.
- One request per connection. Protocol v1 frames are capped at 64 KiB; native
  frames at 32 MiB, private delivery frames at 128 KiB and acknowledgement
  frames at 1 KiB. Each frame has a total 2-second I/O deadline (32 seconds for
  the explicit private-display ACK). Malformed, trailing, incomplete or
  oversized frames are rejected before dispatch. The service polls for
  SIGINT/SIGTERM every 500 ms, exits promptly and removes its own socket.

## Supported local broker operations

`agenturm-storage-service` serves the native history endpoint on Linux and
macOS (and the existing v1 probe/experimental endpoints remain available).
`agenturm broker` is enabled on both platforms:

- Collection and admission: `collect`, `import-traces`, `import-jsonl`,
  `import-evals`, `host record` and `attention`.
- Reads and review: `query`, `review`, `inspect`, `cockpit`, `evals`,
  `eval-detail`, `trace-payload`, `log-text`, `host history`, `attention`,
  `investigate` and `task`.
- Grants and maintenance: `grant check|approve|revoke`, `content list|preview`,
  `backup`, `integrity`, `prune` and `retention`.
- Telemetry: `serve-traces` and `run` use the D-029 loopback listener,
  owner-only 64-hex token file, optional scoped payload capture and idempotent
  replay through the broker writer lease.
- Remote reads: `serve-history` serves the authenticated loopback HTTP/JSON
  protocol v1 reader described below.

Python legacy receiver protocols (`--receiver-protocol python-v0.2.8` attach,
review, investigation, task and native-attention routes) remain Linux-only and
are rejected on macOS. The non-private Findings cockpit investigation route
also remains Linux-only; broker CLI investigation and the separately authorized
private investigation routes are available. `attention native` process binding
is Linux-only. D-030A client options, wire frames, error codes and bounds are
unchanged.

### Scoped content and telemetry

D-016 private operations are only available over the peer-verified IPC
connection, never through the remote HTTP read server. `list_private_prompts`
returns metadata only; prompt, operation detail, eval detail and telemetry
payload/log disclosure require an independent current content grant bound to
the exact source, kind, source fingerprint, history identity/snapshot and
occurrence, are rechecked under the writer fence before delivery, and use the
bounded challenge/ACK delivery path. Revocation or source replacement denies
without private bytes. Telemetry payload/log capture remains opt-in and source
scoped, with exact producer admission bindings enforced by the broker.

## Documented read-only status interface for D-034

Start the authenticated loopback read server with a disposable token file owned
by the client (`0600`, 64 lowercase hex digits, optional single trailing
newline):

```sh
agenturm broker serve-history \
  --broker-config /private/tmp/d30b/broker.json \
  --listen 127.0.0.1:4318 \
  --token-file /private/tmp/d30b/read-token
```

The listener only binds a literal loopback IP, refuses non-loopback `Host`
headers, requires `Authorization: Bearer <token>` on every request, permits one
bounded HTTP/1.1 request per connection, caps request bodies at 16 KiB and
replies at 4 MiB with a 5-second I/O budget. On macOS the broker must have the
reader role configured for the user running `serve-history` (same-user
configuration: `--native-reader "$(id -u):$(id -g)"`).

The smallest status sequence uses only authorized metadata reads:

1. **Authenticated health and history binding**

   ```http
   GET /api/health HTTP/1.1
   Host: 127.0.0.1:4318
   Authorization: Bearer <token>
   ```

   A `200 OK` JSON object reports `"status":"ok"`, `"read_only":true`,
   `"version":"<crate version>"`, `"format":"agenturm.http-history/1"` and the
   exact current `"history_identity"` read binding. Missing/wrong tokens return
   `401 Unauthorized` (`WWW-Authenticate: Bearer`); unavailable history returns
   `503`.

2. **Freshness and roster metadata**

   Send `X-Agenturm-History-Binding: <history_identity>` with
   `GET /api/sessions?limit=1`. A missing binding returns `428 Precondition
   Required`; a stale logical identity or read incarnation returns `409
   Conflict` and requires a fresh attach. The response contains the pinned
   `snapshot_id`, session rows and `next_cursor` with exact integer fields
   encoded as decimal strings, so a companion can distinguish empty, stale and
   unavailable states without opening SQLite.

3. **Attention counts and freshness clock**

   Use the typed protocol v1 frame over `POST /v1/history/read` with the same
   header and bearer token:

   ```json
   {
     "version": 1,
     "history_identity": "<history_identity>",
     "request": {
       "op": "native_attention",
       "query": {
         "source_id": null,
         "session_id": null,
         "snapshot_id": null,
         "limit": 64,
         "include_receiver_clock": true
       }
     }
   }
   ```

   `native_attention` returns only bounded attention metadata (pending request
   rows, snapshot ID and optional receiver clock). `sessions`, `history`,
   `pending_requests`, `metric_history`, `usage_history`, `execution_clocks`,
   `selected_evals`, `eval_inventory`, `trace_review`, `standalone_trace`,
   `mcp_traces`, `host_history`, `host_inventory`, `check_anchor` and
   `check_event` are the other supported read-only operations. `identity` is
   the only operation accepted with `"history_identity": null`; every other
   request must carry the exact current binding. Remote host reads are denied
   with `403 Forbidden` unless the server was started with `--include-host`.
   No write, private content, database path or local fallback exists on this
   interface.

Other metadata GET routes (`/api/outcomes?source_ids=...`,
`/api/activity`, `/api/mcp`, `/api/metrics`, `/api/hierarchy`,
`/api/traces/<32hex>/spans`, `/api/traces/<32hex>/progress` and opt-in
`/api/host`) require the same bearer token and current history-binding header.
Oversized or malformed requests are rejected before the reader callback.

D-034 should treat `401` as denied configuration, `409`/`428` as stale or
missing binding requiring re-attach, `503` as disconnected/unavailable and a
successful empty `native_attention`/`sessions` page as an empty state. It must
not send prompts or read the SQLite file directly.

## Interoperability and validation commands

The portable D-030A client is unchanged. A Mac client can read a Linux broker's
`serve-history` endpoint and a Linux client can read a Mac broker's endpoint
through any loopback endpoint (use an SSH local forward when the receiver is on
another host because the endpoint must be a literal loopback address).

### Native macOS IPC lifecycle tests

Run on a macOS host (Linux cross-compilation only verifies compilation, not
runtime behavior):

```sh
export CARGO_BUILD_JOBS=1 CARGO_INCREMENTAL=0
cargo test --locked -p agenturm-storage-service --test native_listener
cargo test --locked -p agenturm-storage-service
cargo test --locked -p agenturm-storage-service-contract
cargo test --locked -p agenturm-app --lib broker_cli
cargo test --locked -p agenturm-app --lib remote_history
cargo check --locked -p agenturm-app --all-targets --target aarch64-apple-darwin
cargo clippy --locked -p agenturm-storage-service --all-targets \
  --target aarch64-apple-darwin -- -D warnings
```

Native macOS test names exercised on the Darwin target:

- `native_listener::native_mode_creates_private_fresh_store_and_denies_its_own_uid`
  (foreign UID rejected before bytes; private socket/database modes; clean
  exit; SIGKILL stale endpoint; restart recovery; regular file/symlink/foreign
  listener/startup replacement refusal).
- `native_listener::native_service_holds_exclusive_locks_bounds_shutdown_and_preserves_replacements`
  (competing service instance, D-015 writer arbitration with a read-only
  opener, endpoint replacement preserved on shutdown, bounded SIGTERM
  shutdown and clean restart).
- `native_listener::darwin_same_user_peer_is_verified_for_configured_roles_and_bounds_requests`
  (macOS-only: legitimate same-user peer over `getpeereid`, client rejection of
  the wrong service UID, configured collector+reader role union, unauthorized
  grant administration, wrong receiver ID, oversized native frame bounds and clean
  shutdown).
- `local::tests::darwin_same_user_policy_verifies_kernel_getpeereid_credentials`,
  `native::tests::darwin_configured_same_user_roles_are_all_returned_by_kernel_identity`
  and the existing kernel-peer/oversized-frame/v2/reply-correlation tests in
  `agenturm-storage-service-contract` (Linux and macOS).
- `remote_history::broker_compatibility_tests::portable_client_frames_are_accepted_by_the_broker_reader`,
  `authenticated_loopback_server_round_trips_portable_client_and_rejects_wrong_token`,
  `http_api_tests::metadata_get_requires_bearer_and_current_binding_without_bodies_or_writes`
  and `http_api_tests::oversized_post_request_is_rejected_before_reader_access`.

### Synthetic Mac/Linux client-server compatibility pair

Do not use real user history. Create a fresh private root, a synthetic token and
a synthetic source allowlist on the server host.

Mac server (same-user broker) and Linux client:

```sh
# On macOS (server):
ROOT=/private/tmp/d30b-pair
umask 077 && rm -rf "$ROOT" && mkdir -m 700 "$ROOT" \
  && mkdir -m 700 "$ROOT/data" \
  && mkdir -m 2710 "$ROOT/transport"
UID_N=$(id -u); GID_N=$(id -g)
agenturm-storage-service \
  --data-root "$ROOT/data" --transport-dir "$ROOT/transport" \
  --receiver-id receiver:interop --client-uid "$UID_N" --client-gid "$GID_N" \
  --native-sources harness.test --native-reader "$UID_N:$GID_N" &

printf '{"version":1,"socket":"%s/transport/agenturm-native-storage-v1.sock","receiver_id":"receiver:interop","service_uid":%s,"service_gid":%s}\n' \
  "$ROOT" "$UID_N" "$GID_N" > "$ROOT/broker.json"
python3 -c 'import secrets; print(secrets.token_hex(32))' > "$ROOT/read-token"
chmod 600 "$ROOT/read-token"
agenturm broker serve-history --broker-config "$ROOT/broker.json" \
  --listen 127.0.0.1:4318 --token-file "$ROOT/read-token"

# On Linux (client). Forward the Mac's loopback port through SSH first:
#   ssh -N -L 4318:127.0.0.1:4318 <mac-user>@<mac-host>
# Copy the synthetic token to a client-owned 0600 file, then:
agenturm cockpit --endpoint http://127.0.0.1:4318 --token-file /private/tmp/read-token
```

Linux server (dedicated non-root service/client accounts; names are
placeholders for disposable test accounts) and Mac client:

```sh
# On Linux (server), with unprivileged svc/collect/read test accounts:
ROOT=/tmp/d30b-pair
umask 077 && rm -rf "$ROOT" && mkdir -m 700 "$ROOT" \
  && mkdir -m 700 -o svc "$ROOT/data" \
  && mkdir -m 2710 -o svc "$ROOT/transport"
SVG_UID=$(id -u svc); SVG_GID=$(id -g svc)
COL_UID=$(id -u collect); COL_GID=$(id -g collect)
READ_UID=$(id -u read); READ_GID=$(id -g read)
# The transport group and reader peer GID must be a shared client group;
# grant the same client GID to collect/read roles or run the reader with it.
agenturm-storage-service --data-root "$ROOT/data" --transport-dir "$ROOT/transport" \
  --receiver-id receiver:interop --client-uid "$COL_UID" --client-gid "$COL_GID" \
  --native-sources harness.test --native-reader "$READ_UID:$READ_GID" &
printf '{"version":1,"socket":"%s/transport/agenturm-native-storage-v1.sock","receiver_id":"receiver:interop","service_uid":%s,"service_gid":%s}\n' \
  "$ROOT" "$SVG_UID" "$SVG_GID" > "$ROOT/broker.json"
python3 -c 'import secrets; print(secrets.token_hex(32))' > "$ROOT/read-token"
chmod 600 "$ROOT/read-token"
# Run serve-history as the dedicated reader account with the broker config:
agenturm broker serve-history --broker-config "$ROOT/broker.json" \
  --listen 127.0.0.1:4318 --token-file "$ROOT/read-token"

# On macOS (client). Forward the Linux loopback port through SSH first:
#   ssh -N -L 4318:127.0.0.1:4318 <linux-user>@<linux-host>
# Copy the synthetic token to a client-owned 0600 file, then:
agenturm cockpit --endpoint http://127.0.0.1:4318 --token-file /private/tmp/read-token
```

Run the portable client validation on both platforms against the synthetic
fixtures (`cargo test --locked -p agenturm-app --lib remote_history`) and verify
invalid token, stale history binding and oversized requests produce `401`,
`409` and `400`/error responses without blocking or leaking private data.

## Validation limits and native evidence

This implementation was compiled and tested on Linux (`x86_64-unknown-linux-gnu`)
and cross-checked for Darwin configuration with
`cargo check --all-targets --target aarch64-apple-darwin` using a local C
compiler wrapper that removes Apple-specific flags. Native macOS runtime
execution of `getpeereid`, same-user IPC, signal shutdown and the Mac/Linux
loopback pair was not performed in this session; those require the native
`aarch64-apple-darwin` commands above on an Apple Silicon host. Linux
cross-checks do not prove macOS runtime behavior.
