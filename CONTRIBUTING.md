# Contributing

Agenturm is a Rust workspace. Install the pinned toolchain from
[`rust-toolchain.toml`](rust-toolchain.toml), then validate changes from the
repository root:

Read the [workspace and plugin architecture guide](docs/rust-workspace-architecture.html)
before adding a crate; it describes where host contracts, providers, storage,
and test-only fixtures belong. For cockpit rendering, use the [visual component sheet and capture recipes](docs/cockpit-visual-system.html).

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

For changes to a bundled release, also run the relevant `scripts/verify-rust-*.sh`
check on its supported platform. Keep changes focused, add or update Rust tests
for behavior changes, and avoid committing local databases, session captures,
credentials, or real customer telemetry.

## Release checklist

Every version release must complete all of these steps, in order, so the
download URLs, the curl installer, and the website never drift apart:

1. Bump `version` in the workspace `Cargo.toml` (and `Cargo.lock`) to the new
   release version.
2. Add the `CHANGELOG.md` entry and `docs/releases/rust-<version>.md` plus the
   self-contained `docs/releases/rust-<version>.html` release notes; update the
   version references in `docs/install.md` and `docs/install.html`.
3. Merge the release commit, then tag the merge commit `rust-v<version>` and
   push the tag. The Linux and macOS bundle workflows attach the qualified
   `linux-x86_64`, `linux-aarch64` and `macos-aarch64` archives (plus `.sha256`
   files) to a draft GitHub release.
4. Wait for every attach job to succeed, then publish the release
   (`gh release edit rust-v<version> --draft=false`) and confirm the download
   URL returns 200:
   `https://github.com/abhishekash/agenturm/releases/download/rust-v<version>/agenturm-<version>-linux-x86_64.tar.gz`
5. Pin the new version and the three asset SHA-256 digests in
   `scripts/install-rust-bootstrap.sh`, update the expectation in
   `scripts/verify-curl-install.sh`, and run that script end to end (real
   download, checksum, bundle layout). Merge as its own pin commit.
6. Sync the identical installer to the website repository
   (`abhishekash/agenturm-dev`, `public/install.sh`, PR titled
   "Publish the verified Agenturm <version> installers"), merge it so the
   deploy publishes it, and verify the live script at
   `https://www.agenturm.dev/install.sh` reports the new version and digests
   (ideally by running it into a temporary install directory).
