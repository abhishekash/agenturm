# Receiver and OTLP

Start the local OTLP/HTTP receiver:

```bash
agenturm serve-traces --listen 127.0.0.1:14318 \
  --db ~/.local/state/agenturm-rust/history.sqlite --source-id otlp.local
```

`serve-traces` accepts only a loopback IP and port, and requires explicit `--db`
and `--source-id otlp.<id>` arguments. The cockpit's managed database defaults to
`$XDG_STATE_HOME/agenturm-rust/history.sqlite`, or
`~/.local/state/agenturm-rust/history.sqlite` when XDG state is unset; on macOS
the fallback is `~/Library/Application Support/Agenturm/Rust/history.sqlite`.
The state directory and new database are owner-only. The receiver accepts OTLP
traces, logs, and metrics at `/v1/traces`, `/v1/logs`, and `/v1/metrics` in
protobuf or JSON.

Point an OpenTelemetry SDK at the receiver:

```bash
export OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:14318
export OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf
# If the receiver was started with --token-file, configure:
# Authorization: Bearer VALUE
```

Generic OTLP is accepted without authentication when no token is supplied. When
`--token-file` is supplied, the file must be an owner-only regular file (no
symlink, owned by the running user) containing exactly 64 lowercase hexadecimal
characters, optionally followed by a newline. `serve-traces` reads the token
from that file and never creates or publishes token files; the token generated
in memory by `agenturm run` local capture is not written to disk. Exporters must
set `Authorization: Bearer VALUE` themselves.

Capturing private payloads or log text requires both `--payload-scope` and
`--token-file`; `--capture-log-text` additionally requires them. Native attention
also requires a token. In any authenticated mode, every request must send the
matching `Authorization: Bearer VALUE` or receives HTTP 401.

The terminal cockpit starts an embedded loopback receiver while collection is
active. To attach to an existing authenticated receiver, supply the endpoint and
token file:

```bash
agenturm cockpit --endpoint http://127.0.0.1:14318 --token-file /path/to/token
```

The endpoint must be a literal loopback IP and port. Remote attach reads
metadata; private evidence requires a local or broker content reader.

Requests must use a Host header matching the bound address or
`localhost:<port>`; browser Origin headers are rejected. The receiver accepts
only loopback listeners and has no TLS or reverse-proxy support, so do not
expose it to a network. The token does not isolate other programs running as the
same OS user, and the receiver does not provide multiuser authorization.

Connections are handled one at a time with a 3-second total header-and-body read
budget. Stalled or slow reads receive HTTP 408 when a response can still be
sent. Oversized headers receive 431, bodies over 4 MiB receive 413, unsupported
media types receive 415, and storage or admission failures receive 503 Service
Unavailable. These limits do not make the local collector an internet-facing
service.

### JSONL file watching

Use `agenturm watch-jsonl --file path/to/spans.jsonl --db <path> --source-id
otlp.<id>` to follow native span records on Linux and macOS. The watched input
must be a regular file at a non-symlink path, separate from the database and its
sidecars. `--interval-ms` accepts 100 to 60000 (default 500). Use `agenturm
import-jsonl --file <path|-> ...` for a one-shot import.

### Storage and retention

`serve-traces` requires an explicit `--db` path. The Rust CLI does not detect,
relocate, or migrate a legacy `./observatory.db`; back up the database file
before moving it. Managed histories retain evidence indefinitely. Starting
collection disables age policies carried forward by older collectors and
preserves any cutoff already applied. Standalone receivers and imports leave
retained evidence in place. The recent-session backfill window controls which
native sessions Agenturm reads for new evidence.

For the process-launcher workflow, see the [usage guide](usage.md).

`cockpit --once` waits up to 15 seconds for initial discovery/index readiness.
Exit 0 means a ready snapshot, including a known empty store; 2 means an
input/read failure; 3 means the readiness deadline expired; 130 means
interruption. Non-ready output does not print false zero totals. A large first
upgrade can take longer than this deadline; the receiver reports progress and
resumes interrupted work.
