# Mac Essentials release gate (D-014)

This gate qualifies the packaged Apple Silicon artifact itself; a developer
binary, Linux test run, or cross-compile is not evidence for it. It uses no
Apple Developer account, certificate, notarization or paid credentials. The
bundle remains unsigned (`"signature": "unsigned"`, `"notarization": "none"`),
and testing never publishes a release.

## What runs natively

The existing `Build native Apple Silicon candidate` job in
[`rust-macos-bundle.yml`](../.github/workflows/rust-macos-bundle.yml) runs on a
GitHub-hosted `macos-15` arm64 runner and:

1. Builds the release bundle with `scripts/build-rust-macos-bundle.sh`,
   verifies the archive checksum sidecar, checks every binary is `arm64` with a
   `minos 13.0` build stamp, and preserves the release/version metadata.
2. Runs `scripts/verify-rust-macos-candidate.sh "$ARCHIVE"` on the exact
   compressed archive and matching SHA-256 sidecar. The verifier rejects any
   non-Darwin/non-arm64 host and unpacks the bundle into a canonical temporary
   directory.
3. Runs `scripts/verify-rust-macos-install.sh "$ARCHIVE"` to preserve the
   direct-download install/uninstall qualification.
4. Writes `macos-qualification.txt` alongside the qualified archive containing
   the tested source SHA, native runner URL, archive SHA-256, version, verifier
   check count and the passed scenario flags. The job uploads that file with the
   candidate artifact; the release-attachment job remains tag-only and
   unchanged.

GitHub-hosted macOS runner capacity can queue. The gate deliberately adds no
second macOS job: the existing candidate job runs the updated packaged verifier
on the real artifact.

## Packaged verifier coverage

`scripts/verify-rust-macos-candidate.sh` runs the packaged `agenturm`,
`agenturm-plugin-host` and all five bundled adapters with `env -i`, an isolated
`HOME`, an isolated `TMPDIR` and an empty `PATH` directory. Synthetic sources
and fixture state live only under its canonical temporary directory. `jq`, `sqlite3`
and Python 3 are host-side test drivers; the packaged executable never sees
them. `scripts/macos_candidate_cockpit.py` drives the real cockpit through a
controlling PTY with the standard library only.

Before/after expectations recorded by the gate:

| Scenario | Before (P-001 baseline) | Required after evidence |
| --- | --- | --- |
| Discovery and collection | Only Codex/Pi usage collection was exercised; macOS native-context consumers were bypassed. | Bundled `discover --sessions-per-harness 8` finds all five plugin IDs (including both Pi sources) through the bundle catalog; both discovered and explicit configs collect with `ACK sent=true`; `query` contains usage/lifecycle facts without prompts or private sentinels. |
| Explicit archive cockpit (`cockpit --db <history>` with adjacent `sources.json`) | Native names resolved to an empty map and prompt history returned Linux-only unavailable. | Roster shows all named sessions and Kiro/unnamed fallbacks; Pi's recorded project group and inspector `Native session workspace` are visible; all five providers reveal their exact user prompt. |
| Live startup cockpit (`cockpit` with no `--db`) | Live startup path was untested on native macOS. | The isolated fresh HOME skips local tracing setup, discovers and collects the five bundled roots into `Library/Application Support/Agenturm/Rust/history.sqlite` with `.cockpit-sources.json`, and passes the same roster/project/prompt checks. |
| Explicit names, project context and fallback | Named/project metadata was absent on macOS; Kiro/unnamed had no verified native title. | Codex, Claude, Pi and OpenCode show their explicit titles; `Kiro session` (and unnamed `Pi session` / `OpenCode session`) keep stable fallbacks without inventing a title from prompt text; workspace context comes from the recorded native session, not a shell directory. |
| Local calendar/time | Local-day tests were synthetic only; native macOS runtime was unverified. | With a 1-second pair at `America/Los_Angeles` local midnight, the packaged cockpit reports `T Today 1` and Today shows only the midnight row; with `TZ=UTC` the same fixture reports the expected non-1 count (0 or 2), proving the local timezone boundary is applied. |
| Doctor diagnostics | Capability checks and roster names had not been confirmed from the packaged artifact. | `doctor --json` reports platform macOS, architecture aarch64, matching binary version, `capability.prompt_history=available` and `capability.native_names=available`; the live follow config also reports `overall=ok` with all five source checks and recorded sources available; neither human nor JSON output leaks the isolated HOME or private sentinels. |
| Prompt list/reveal and 101 pagination | Prompt listing/reveal was Linux-only on macOS. | Grant-free `content list`/`preview` match the exact committed user text for every provider and unnamed session after `content revoke`; duplicate `shared-session-003` stays source-scoped; the 101-prompt fixture lists 101 ordered unique rows with the time tie preserved and the cockpit pages `100 loaded` then `101 loaded`, showing the oldest exact row without assistant/tool payloads. |
| Source mutation refusal | Missing/mutated source behavior was untested on the packaged macOS artifact. | Explicit cockpit refuses the previously revealed prompt after same-content inode replacement and after source removal, then CLI list/preview also refuse and the durable `query` output is unchanged. Live cockpit refuses after source removal while the retained roster row remains, then restores the synthetic file for the post-startup diagnostics check. |
| Private sentinel and operation boundary | No packaged assertion existed for non-user/operation data or private-operation denial. | Assistant, tool and operation sentinels never appear in query, doctor, prompt-list/preview metadata, CLI errors or cockpit transcripts before approval; `content preview --kind codex.mcp_payload` fails without its own approval, an explicit source-scoped grant reveals only the exact proven occurrence, and revocation denies it again without printing private bytes. |
| Artifact and feature metadata | Candidate verifier checked only archive/version name and discover/collect/query/backup. | `release-metadata.json` preserves target, arm64, minimum macOS 13.0, unsigned/none signing, integrity, foreground collection and unsupported features; `agenturm-plugins.json` preserves all five plugin IDs, `source-adapter/1` + `configured-root/1` features, observation format and matching adapter SHA-256 digests; existing Linux bundle checks are untouched and remain green. |

## Native evidence required for closure

A Linux cross-check cannot satisfy this gate. On the integrated revision, run
the Apple Silicon candidate workflow (or the verifier on an arm64 macOS host)
and record in Beads:

- native runner URL and runner OS/architecture;
- tested source SHA and exact archive SHA-256;
- verifier check count and the `macos-qualification.txt` scenario flags;
- native Rust test counts for the Essentials surface, for example:

```sh
cargo test --workspace --locked
export AGENTURM_RUNTIME_PLUGIN_HOST="$PWD/target/debug/agenturm-plugin-host"
for provider in pi codex claude kiro opencode; do
  export "AGENTURM_RUNTIME_$(echo "$provider" | tr '[:lower:]' '[:upper:]')_ADAPTER=$PWD/target/debug/agenturm-$provider-harness"
done
cargo test --locked -p agenturm-app --test prompt_content
cargo test --locked -p agenturm-app --test macos_synthetic_fixtures
cargo test --locked -p agenturm-app --test macos_synthetic_fixtures \
  --test macos_codex_roster --test macos_pi_roster \
  --test macos_opencode_roster --test macos_kiro_roster
cargo test --locked -p agenturm-app --lib doctor
cargo test --locked -p agenturm-app --lib local_day
cargo test --locked -p agenturm-app --lib native_session_context
```

Only counts actually printed by the native run should be reported. The
`scripts/verify-rust-macos-candidate.sh` run must name its archive and matching
checksum; a developer `target/` binary is not accepted as artifact evidence.

## Explicit-archive diagnostics note

The explicit archive configs in this gate use the per-file `source_root` paths
emitted by `discover` so they match the prompt-proof contract. Doctor's
provider-source check currently validates configured roots as provider
directories for JSONL harnesses, so those file-root entries are reported as
blocking `invalid` in the explicit-archive doctor report even though its
capability, catalog, host, history and recorded-source checks are available.
That doctor behavior is D-012 scope and is not changed here; the gate asserts
the healthy `overall=ok` report against the live follow config, whose roots are
provider directories.

## Local Linux-side preparation checks

These checks can be run before a native runner is available, but they are not
native evidence:

```sh
bash -n scripts/verify-rust-macos-candidate.sh
python3 -m py_compile scripts/macos_candidate_cockpit.py
# Inspect workflow YAML and confirm candidate-only execution on PRs/pushes.
python3 - <<'PY'
import pathlib
try:
    import yaml
except ImportError:
    print("PyYAML unavailable; inspect .github/workflows/rust-macos-bundle.yml manually")
else:
    data = yaml.safe_load(pathlib.Path(".github/workflows/rust-macos-bundle.yml").read_text())
    assert data["jobs"]["candidate"]["runs-on"] == "macos-15"
    assert data["jobs"]["publish-macos"]["if"].startswith("github.ref_type == 'tag'")
    print("workflow YAML parsed")
PY
```
