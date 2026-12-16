# Rust release and Homebrew tap automation (D-033)

This document describes the Apple Silicon release and `abhishekash/homebrew-tap`
flow implemented in `.github/workflows/rust-macos-bundle.yml`. Nothing here
requires an Apple ID, Developer ID certificate, notarization, App Store account
or Apple signing secret.

## Release contract

- Tag: `rust-v<version>` (exact `X.Y.Z`).
- Archives and sidecars: `agenturm-<version>-<target>.tar.gz` and
  `agenturm-<version>-<target>.tar.gz.sha256` for `macos-aarch64`,
  `linux-x86_64` and `linux-aarch64`.
- Public URL:
  `https://github.com/abhishekash/agenturm/releases/download/rust-v<version>/<asset>`.
- Sidecar: one newline-terminated line, at most 256 bytes,
  `<64 lowercase hex SHA-256>  <archive filename>\n`.
- The tap formula path in `abhishekash/homebrew-tap` is `Formula/agenturm.rb`.
  Its version is the Rust `X.Y.Z` version (not `rust-v`), and its URLs use the
  `rust-v<version>` release tag. The formula installs the complete bundle under
  `libexec/agenturm`, links `bin/agenturm`, and keeps the Codex/Pi discovery and
  collection test plus the package adapters in the bundle.

## What the workflow does

1. **Candidate build once on Apple Silicon.** `candidate` runs on `macos-15`
   and `scripts/build-rust-macos-bundle.sh` builds all seven executables once,
   finalizes local ad-hoc signatures only if a binary is not already valid
   (`codesign --force --sign - --timestamp=none`, no identity or credentials),
   then writes the plugin pins/catalog and `release-metadata.json` after those
   signatures are final. The archive and SHA-256 sidecar are produced once.
   The candidate unpack check preserves arm64/minimum macOS 13.0, `codesign
   --verify --strict`, the D-032 layout/version/metadata contract, and the
   D-014 packaged verifier and install verifier. On tag builds the archive
   version must match `rust-v<version>`.
2. **Draft assembly on the tag event.** `publish-macos` attaches only the
   qualified macOS archive and sidecar to the tag's draft GitHub Release,
   refuses to replace different existing bytes, checks that the tag still
   points at the qualified commit, and verifies the uploaded asset digests.
   Linux jobs attach the other two target archives and sidecars to the same
   draft release.
3. **Authorized release publication.** Publishing a non-prerelease
   `rust-vX.Y.Z` GitHub Release is the event that advances the tap.
   `update-homebrew-tap` never runs for pull requests, pushes to `main`,
   workflow dispatch or draft/prerelease releases.
4. **Verify public release assets before touching the tap.** The release job
   downloads all six assets from the exact public
   `https://github.com/abhishekash/agenturm/releases/download/rust-v<version>/...`
   URLs. `scripts/stage-agenturm-homebrew-formula.py` then verifies:
   - `gh release view --json assets` metadata URLs and digests match the exact
     files and the expected tag;
   - every sidecar is strict one-line `<digest>  <filename>\n` and matches the
     archive bytes;
   - every archive has the closed bundle inventory (no links, hardlinks,
     special files, duplicates or extra members), matching root directory and
     plugin catalog, adapter SHA-256 pins, and macOS release metadata
     (`aarch64-apple-darwin`, `arm64`, `13.0`, unsigned/no notarization);
   - the version in the tag, asset names, sidecar names, archive roots and
     formula all agree.
   A version or checksum mismatch exits nonzero before modifying the formula.
5. **Safe tap update.** The job clones `abhishekash/homebrew-tap` main into a
   temporary runner directory, stages `Formula/agenturm.rb` from the verified
   release digests, and models the existing tap formula:
   - a different older version is updated and committed;
   - the identical formula for the same version is a no-op rerun (no commit or
     push);
   - the same version with different digests or a downgrade is refused without
     changing the file.
   Only `Formula/agenturm.rb` may change; the workflow commits and pushes it
   with `HOMEBREW_TAP_TOKEN`.

### Required repository secret

`HOMEBREW_TAP_TOKEN` must be configured in `abhishekash/agenturm` with write
access to `abhishekash/homebrew-tap` contents (for example a fine-grained PAT
limited to that repository). It is a GitHub authorization token for the
separate tap repository, not an Apple credential. If it is absent, the release
job fails before cloning or changing the tap. Do not publish a release from a
pull request or use a PR workflow to exercise this job.

## Local dry-run and packaging checks

Run on Linux from the repository root:

```sh
bash -n scripts/build-rust-macos-bundle.sh
bash -n scripts/verify-rust-macos-release.sh
PYTHONPYCACHEPREFIX=/tmp/agenturm-pycache \
  python3 -m py_compile scripts/stage-agenturm-homebrew-formula.py
bash scripts/verify-rust-macos-release.sh
```

`scripts/verify-rust-macos-release.sh` uses only local synthetic release
mirrors and a temporary fixture tap checkout. It covers valid create/update,
identical rerun no-op, downgrade and same-version drift refusal, archive/sidecar
and release metadata version/checksum mismatches, closed-inventory/metadata/
adapter failures, formula URL downloading through a local GitHub Release mirror,
and a host Linux x86_64 curl bootstrap install from the same fixture mirror. It
never publishes a release, contacts the network or pushes a tap.

## Native Apple Silicon and Homebrew qualification still required

Cross-checks on Linux do not prove native Mach-O signing, execution or Homebrew
behavior. Run these on an arm64 macOS 13+ host or disposable `macos-15` runner
(not an operator's tap/prefix):

```sh
# Native candidate, signing/layout and install qualification.
bash -n scripts/build-rust-macos-bundle.sh
scripts/build-rust-macos-bundle.sh "$RUNNER_TEMP/agenturm-macos-bundle"
archive=$(find "$RUNNER_TEMP/agenturm-macos-bundle" -maxdepth 1 -name 'agenturm-*-macos-aarch64.tar.gz')
scripts/verify-rust-macos-candidate.sh "$archive"
scripts/verify-rust-macos-install.sh "$archive"

# Clone a disposable tap checkout and expose it as abhishekash/tap on this
# disposable runner. Save the previous formula for the upgrade path.
tap_checkout=$(mktemp -d)/homebrew-tap
git clone --depth 1 --branch main https://github.com/abhishekash/homebrew-tap.git "$tap_checkout"
previous_formula=$(mktemp)
cp "$tap_checkout/Formula/agenturm.rb" "$previous_formula"
tap_link="$(brew --repository)/Library/Taps/abhishekash/homebrew-tap"
brew untap abhishekash/tap 2>/dev/null || true
mkdir -p "$(dirname "$tap_link")"
ln -sfn "$tap_checkout" "$tap_link"

# release-dir contains the six assets downloaded from the exact release URLs;
# release-assets.json is:
# gh release view "rust-v$VERSION" --repo abhishekash/agenturm --json assets
python3 scripts/stage-agenturm-homebrew-formula.py \
  --version "$VERSION" --release-dir "$RELEASE_DIR" \
  --release-assets "$RELEASE_ASSETS_JSON" --tap-dir "$tap_checkout"

# Fresh install, formula validation, adapter layout and saved history.
brew style "$tap_checkout/Formula/agenturm.rb"
brew audit --strict --new --online --formula abhishekash/tap/agenturm
HOMEBREW_NO_INSTALL_FROM_API=1 HOMEBREW_NO_AUTO_UPDATE=1 \
  brew install abhishekash/tap/agenturm
brew test --verbose abhishekash/tap/agenturm
agenturm --version
test -f "$(brew --prefix)/libexec/agenturm/agenturm-plugins.json"
ruby -rjson -e 'c=JSON.parse(File.read(ARGV[0])); abort unless c["version"]==1 && c["plugins"].length==5' \
  "$(brew --prefix)/libexec/agenturm/agenturm-plugins.json"
for adapter in codex pi claude kiro opencode; do
  test -x "$(brew --prefix)/libexec/agenturm/bin/agenturm-$adapter-harness"
done
history="$HOME/Library/Application Support/Agenturm/Rust/history.sqlite"
mkdir -p "$(dirname "$history")"
printf 'upgrade-history-retained\n' > "$history"
history_file="$HOME/.config/agenturm/config.toml"
mkdir -p "$(dirname "$history_file")"
printf 'upgrade-config-retained\n' > "$history_file"
before_hashes=$(shasum -a 256 "$history" "$history_file")
HOMEBREW_NO_AUTO_UPDATE=1 brew uninstall abhishekash/tap/agenturm

# Upgrade path: install the previous formula, stage the verified new formula,
# then upgrade and confirm the same history/config survive.
cp "$previous_formula" "$tap_checkout/Formula/agenturm.rb"
HOMEBREW_NO_INSTALL_FROM_API=1 HOMEBREW_NO_AUTO_UPDATE=1 \
  brew install abhishekash/tap/agenturm
python3 scripts/stage-agenturm-homebrew-formula.py \
  --version "$VERSION" --release-dir "$RELEASE_DIR" \
  --release-assets "$RELEASE_ASSETS_JSON" --tap-dir "$tap_checkout"
HOMEBREW_NO_INSTALL_FROM_API=1 HOMEBREW_NO_AUTO_UPDATE=1 \
  brew upgrade abhishekash/tap/agenturm
brew test --verbose abhishekash/tap/agenturm
[[ $(shasum -a 256 "$history" "$history_file") == "$before_hashes" ]]
HOMEBREW_NO_AUTO_UPDATE=1 brew uninstall abhishekash/tap/agenturm
rm -f "$tap_link"
```

Also compare the formula's three `sha256` values and the curl bootstrap's pins
against the release asset digests for the same version, and run
`scripts/verify-curl-install.sh` in an isolated HOME/prefix alongside the brew
upgrade to confirm both routes preserve history and install the same version.
