#!/usr/bin/env bash
# Dry-run the release packaging and Homebrew tap staging checks against local
# synthetic release mirrors. No network access, release publication or tap push
# occurs here.
set -euo pipefail
umask 077

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
helper="$script_dir/stage-agenturm-homebrew-formula.py"
bootstrap_src="$script_dir/install-rust-bootstrap.sh"
build_src="$script_dir/build-rust-macos-bundle.sh"

work=$(mktemp -d "${TMPDIR:-/tmp}/agenturm-release-check.XXXXXXXX")
cleanup() { rm -rf -- "$work"; }
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

fail() { printf 'error: verification failed: %s\n' "$*" >&2; exit 1; }
assert_contains() {
    case "$1" in *"$2"*) ;; *) fail "expected '$1' to contain '$2'" ;; esac
}
file_sha() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    else
        shasum -a 256 "$1" | awk '{print $1}'
    fi
}

bash -n "$build_src"
PYTHONPYCACHEPREFIX="$work/pycache" python3 -m py_compile "$helper"

cat > "$work/make_fixture.py" <<'PY'
import hashlib
import io
import json
import os
import sys
import tarfile
from pathlib import Path

mirror_root = Path(sys.argv[1])
version = sys.argv[2]
mutation = sys.argv[3] if len(sys.argv) > 3 else "good"
mirror_root.mkdir(parents=True, exist_ok=True)
release_dir = mirror_root / f"rust-v{version}"
release_dir.mkdir(parents=True, exist_ok=True)

adapters = ("codex", "pi", "claude", "kiro", "opencode")
discoveries = {
    "codex": {"namespace": "codex", "root_env": "CODEX_HOME", "default_root": ".codex/sessions", "env_suffix": "sessions", "shape": "codex_jsonl_tree"},
    "pi": {"namespace": "pi", "root_env": "PI_CODING_AGENT_DIR", "default_root": ".pi/agent/sessions", "env_suffix": "sessions", "shape": "jsonl_tree"},
    "claude": {"namespace": "claude", "root_env": "CLAUDE_CONFIG_DIR", "default_root": ".claude/projects", "env_suffix": "projects", "shape": "jsonl_tree"},
    "kiro": {"namespace": "kiro", "root_env": "KIRO_HOME", "default_root": ".kiro/sessions", "env_suffix": "sessions", "shape": "kiro_jsonl_tree"},
    "opencode": {
        "namespace": "opencode",
        "root_env": "OPENCODE_DB",
        "default_root": ".local/share/opencode/opencode.db",
        "macos_default_root": "Library/Application Support/opencode/opencode.db",
        "fallback_base_env": "XDG_DATA_HOME",
        "fallback_suffix": "opencode/opencode.db",
        "shape": "sqlite_file",
    },
}
unsupported = [
    "x86_64-apple-darwin",
    "Rosetta",
    "systemd",
    "managed-background-service",
    "Linux-only-process-inspection",
    "workspace-backup-restore",
    "private-content-capture",
]


def sha(data):
    return hashlib.sha256(data).hexdigest()


def add_dir(tar, name):
    info = tarfile.TarInfo(name)
    info.type = tarfile.DIRTYPE
    info.mode = 0o755
    info.mtime = 0
    tar.addfile(info)


def add_file(tar, name, data, mode):
    info = tarfile.TarInfo(name)
    info.size = len(data)
    info.mode = mode
    info.mtime = 0
    tar.addfile(info, io.BytesIO(data))


def add_symlink(tar, name, target):
    info = tarfile.TarInfo(name)
    info.type = tarfile.SYMTYPE
    info.linkname = target
    info.mode = 0o777
    info.mtime = 0
    tar.addfile(info)


def binary_bytes(name, app):
    if app:
        return (
            "#!/bin/sh\n"
            'if [ "${1:-}" = "--version" ]; then\n'
            f"    printf 'agenturm {version}\\n'\n"
            "    exit 0\n"
            "fi\n"
            f"printf 'synthetic agenturm {version}\\n'\n"
        ).encode()
    return f"#!/bin/sh\nprintf 'synthetic {name} {version}\\n'\n".encode()


expected_assets = []
for target in ("macos-aarch64", "linux-x86_64", "linux-aarch64"):
    archive_name = f"agenturm-{version}-{target}.tar.gz"
    sidecar_name = f"{archive_name}.sha256"
    archive_path = release_dir / archive_name
    sidecar_path = release_dir / sidecar_name
    is_macos = target == "macos-aarch64"
    root_version = "9.9.8" if mutation == "wrong_root" and is_macos else version
    root = f"agenturm-{root_version}-{target}"
    binaries = ["agenturm", "agenturm-plugin-host"]
    if not is_macos:
        binaries += ["agenturm-connector", "agenturm-storage-service"]
    binaries += [f"agenturm-{adapter}-harness" for adapter in adapters]
    omitted = set()
    if mutation == "missing_adapter" and is_macos:
        omitted.add("agenturm-kiro-harness")
    binary_data = {}
    for binary in binaries:
        if binary in omitted:
            continue
        binary_data[binary] = binary_bytes(binary, binary == "agenturm")

    plugins = []
    for adapter in adapters:
        executable = f"agenturm-{adapter}-harness"
        digest = sha(binary_data[executable]) if executable in binary_data else "0" * 64
        if mutation == "adapter_digest" and is_macos and adapter == "codex":
            digest = "f" * 64
        plugins.append(
            {
                "plugin_id": f"example.rust-{adapter}-harness",
                "adapter": f"bin/{executable}",
                "sha256": digest,
                "protocol": 1,
                "features": ["source-adapter/1", "configured-root/1"],
                "observation_format": "agenturm-observations/1",
                "discovery": discoveries[adapter],
            }
        )
    resources = {
        "LICENSE": f"Synthetic Agenturm license {version}\n".encode(),
        "INSTALL.md": f"# Synthetic Agenturm install notes {version}\n".encode(),
        "agenturm-plugins.json": (json.dumps({"version": 1, "plugins": plugins}, separators=(",", ":")) + "\n").encode(),
    }
    if is_macos:
        resources["install-rust-macos.sh"] = f"#!/bin/sh\nprintf 'synthetic macOS installer {version}\\n'\n".encode()
        metadata = {
            "schema_version": 1,
            "target": "aarch64-apple-darwin",
            "architectures": ["arm64"],
            "minimum_macos": "13.0",
            "distribution": "direct-github-release",
            "signature": "unsigned",
            "notarization": "none",
            "integrity": "HTTPS download plus SHA-256 sidecar",
            "collection_mode": "foreground-cockpit",
            "unsupported": unsupported,
        }
        if mutation == "wrong_arch" and is_macos:
            metadata["target"] = "x86_64-apple-darwin"
            metadata["architectures"] = ["x86_64"]
        resources["release-metadata.json"] = (json.dumps(metadata, indent=2) + "\n").encode()

    with tarfile.open(archive_path, "w:gz") as archive:
        add_dir(archive, f"{root}/")
        add_dir(archive, f"{root}/bin/")
        for name in ("LICENSE", "INSTALL.md", "agenturm-plugins.json", "install-rust-macos.sh", "release-metadata.json"):
            if name in resources:
                mode = 0o755 if name == "install-rust-macos.sh" else 0o644
                add_file(archive, f"{root}/{name}", resources[name], mode)
        for binary in binaries:
            if binary in omitted:
                continue
            if mutation == "symbolic_link" and is_macos and binary == "agenturm-codex-harness":
                add_symlink(archive, f"{root}/bin/{binary}", "agenturm")
                continue
            add_file(archive, f"{root}/bin/{binary}", binary_data[binary], 0o755)
        if mutation == "extra_member" and is_macos:
            add_file(archive, f"{root}/EXTRA", b"unexpected\n", 0o644)

    archive_digest = sha(archive_path.read_bytes())
    if mutation == "checksum_mismatch" and is_macos:
        with archive_path.open("ab") as handle:
            handle.write(b"corrupt")
    sidecar_digest = archive_digest
    if mutation == "wrong_sidecar_digest" and is_macos:
        sidecar_digest = "0" * 64
    if mutation != "missing_sidecar" or not is_macos:
        if mutation == "truncated_sidecar" and is_macos:
            sidecar_path.write_text(f"{sidecar_digest}  {archive_name}", encoding="ascii")
        elif mutation == "wrong_sidecar_name" and is_macos:
            sidecar_path.write_text(f"{sidecar_digest}  agenturm-wrong-{target}.tar.gz\n", encoding="ascii")
        elif mutation == "extra_sidecar_line" and is_macos:
            sidecar_path.write_text(f"{sidecar_digest}  {archive_name}\nextra\n", encoding="ascii")
        else:
            sidecar_path.write_text(f"{sidecar_digest}  {archive_name}\n", encoding="ascii")
    expected_assets.extend([archive_name, sidecar_name])


assets = []
for name in expected_assets:
    if mutation == "missing_metadata_asset" and name == f"agenturm-{version}-macos-aarch64.tar.gz.sha256":
        continue
    path = release_dir / name
    if path.exists():
        digest = sha(path.read_bytes())
    elif name.endswith(".sha256"):
        digest = sha(f"{sha((release_dir / name[:-7]).read_bytes())}  {name[:-7]}\n".encode("ascii"))
    else:
        digest = "0" * 64
    if mutation == "metadata_digest_mismatch" and name == f"agenturm-{version}-macos-aarch64.tar.gz":
        digest = "0" * 64
    url = f"https://github.com/abhishekash/agenturm/releases/download/rust-v{version}/{name}"
    if mutation == "wrong_release_url" and name == f"agenturm-{version}-macos-aarch64.tar.gz":
        url = f"https://github.com/abhishekash/agenturm/releases/download/rust-v9.9.8/{name}"
    assets.append({"name": name, "url": url, "digest": f"sha256:{digest}", "state": "uploaded"})

(mirror_root / f"assets-{version}.json").write_text(json.dumps({"assets": assets}, indent=2) + "\n", encoding="utf-8")
PY

mirror="$work/mirror"
python3 "$work/make_fixture.py" "$mirror" 9.9.8 good
python3 "$work/make_fixture.py" "$mirror" 9.9.9 good

tap="$work/tap"
mkdir -p "$tap/Formula"
git -C "$tap" init -q -b main
git -C "$tap" config user.name "Release verification"
git -C "$tap" config user.email "release-verification@example.invalid"

stage() {
    local version=$1 release_dir=$2 assets=$3 tap_dir=$4
    python3 "$helper" --version "$version" --release-dir "$release_dir" --release-assets "$assets" --tap-dir "$tap_dir"
}

status=$(stage 9.9.8 "$mirror/rust-v9.9.8" "$mirror/assets-9.9.8.json" "$tap")
[[ $status == "created 9.9.8" ]] || fail "expected initial formula creation, got: $status"
git -C "$tap" add Formula/agenturm.rb
git -C "$tap" commit -q -m "Seed 9.9.8 formula"
old_hash=$(file_sha "$tap/Formula/agenturm.rb")

status=$(stage 9.9.9 "$mirror/rust-v9.9.9" "$mirror/assets-9.9.9.json" "$tap")
[[ $status == "updated 9.9.8 -> 9.9.9" ]] || fail "expected formula update, got: $status"
formula_path="$tap/Formula/agenturm.rb"
new_hash=$(file_sha "$formula_path")
[[ $new_hash != "$old_hash" ]] || fail "formula update did not change the staged file"
[[ $(git -C "$tap" log -1 --format=%s) == "Seed 9.9.8 formula" ]] || fail "staging helper must not commit the tap checkout"

formula_text=$(cat "$formula_path")
assert_contains "$formula_text" 'version "9.9.9"'
assert_contains "$formula_text" 'bundle = Dir["agenturm-9.9.9-*"]'
assert_contains "$formula_text" 'assert_match "agenturm 9.9.9", shell_output("#{bin}/agenturm --version")'

python3 - "$formula_path" "$mirror/rust-v9.9.9" "$mirror" "9.9.9" > "$work/formula-pairs" <<'PY'
import hashlib
import re
import sys
from pathlib import Path

formula_path = Path(sys.argv[1])
release_dir = Path(sys.argv[2])
mirror = Path(sys.argv[3])
version = sys.argv[4]
formula = formula_path.read_text(encoding="utf-8")
pairs = re.findall(
    r'url "(https://github\.com/abhishekash/agenturm/releases/download/rust-v[^"]+\.tar\.gz)"[ \t]*\n'
    r'(?:[ \t]*version "[^"]+"[ \t]*\n)?[ \t]*sha256 "([0-9a-f]{64})"',
    formula,
)
assert len(pairs) == 3, f"expected three formula archive entries, found {len(pairs)}"
expected_targets = {"macos-aarch64", "linux-x86_64", "linux-aarch64"}
seen_targets = set()
for url, digest in pairs:
    target = next((candidate for candidate in expected_targets if url.endswith(f"-{candidate}.tar.gz")), None)
    assert target is not None, f"unexpected formula URL: {url}"
    assert url == f"https://github.com/abhishekash/agenturm/releases/download/rust-v{version}/agenturm-{version}-{target}.tar.gz"
    archive = release_dir / f"agenturm-{version}-{target}.tar.gz"
    assert digest == hashlib.sha256(archive.read_bytes()).hexdigest(), f"formula digest mismatch for {target}"
    sidecar_digest = (release_dir / f"{archive.name}.sha256").read_text(encoding="ascii").split()[0]
    assert digest == sidecar_digest, f"sidecar mismatch for {target}"
    seen_targets.add(target)
    print(f"{url}\t{digest}")
assert seen_targets == expected_targets
PY

git -C "$tap" add Formula/agenturm.rb
git -C "$tap" commit -q -m "Update fixture tap to 9.9.9"

status=$(stage 9.9.9 "$mirror/rust-v9.9.9" "$mirror/assets-9.9.9.json" "$tap")
[[ $status == "unchanged 9.9.9" ]] || fail "expected identical rerun no-op, got: $status"
[[ $(file_sha "$formula_path") == "$new_hash" ]] || fail "identical rerun changed the formula"
[[ -z $(git -C "$tap" status --porcelain) ]] || fail "identical rerun modified the tap checkout"

expect_stage_failure() {
    local label=$1 version=$2 release_dir=$3 assets=$4 tap_dir=$5 expected_hash=$6
    local output
    if output=$(stage "$version" "$release_dir" "$assets" "$tap_dir" 2>&1); then
        fail "staging unexpectedly accepted $label: $output"
    fi
    [[ $(file_sha "$tap_dir/Formula/agenturm.rb") == "$expected_hash" ]] || fail "$label modified the tap formula"
    [[ -z $(git -C "$tap_dir" status --porcelain) ]] || fail "$label modified the tap checkout"
}

for mutation in checksum_mismatch metadata_digest_mismatch wrong_release_url missing_metadata_asset \
    missing_sidecar truncated_sidecar wrong_sidecar_name extra_sidecar_line wrong_sidecar_digest \
    missing_adapter adapter_digest wrong_arch wrong_root symbolic_link extra_member; do
    bad="$work/bad-$mutation"
    python3 "$work/make_fixture.py" "$bad" 9.9.9 "$mutation"
    expect_stage_failure "$mutation" 9.9.9 "$bad/rust-v9.9.9" "$bad/assets-9.9.9.json" "$tap" "$new_hash"
done

expect_stage_failure "version mismatch" 9.9.10 "$mirror/rust-v9.9.9" "$mirror/assets-9.9.9.json" "$tap" "$new_hash"

downgrade_tap="$work/downgrade-tap"
cp -R "$tap" "$downgrade_tap"
expect_stage_failure "formula downgrade" 9.9.8 "$mirror/rust-v9.9.8" "$mirror/assets-9.9.8.json" "$downgrade_tap" "$(file_sha "$downgrade_tap/Formula/agenturm.rb")"

drift_tap="$work/drift-tap"
cp -R "$tap" "$drift_tap"
sed 's/^  sha256 "[0-9a-f]\{64\}"/  sha256 "0000000000000000000000000000000000000000000000000000000000000000"/' \
    "$drift_tap/Formula/agenturm.rb" > "$work/drift-formula.rb"
mv "$work/drift-formula.rb" "$drift_tap/Formula/agenturm.rb"
git -C "$drift_tap" add Formula/agenturm.rb
git -C "$drift_tap" commit -q -m "Introduce same-version formula drift"
drift_hash=$(file_sha "$drift_tap/Formula/agenturm.rb")
expect_stage_failure "same-version formula drift" 9.9.9 "$mirror/rust-v9.9.9" "$mirror/assets-9.9.9.json" "$drift_tap" "$drift_hash"

# Both distribution routes must resolve to the same verified archive bytes:
# fetch each formula URL through a local GitHub Release mirror, then install the
# host Linux x86_64 fixture through the curl bootstrap with matching pins.
fakebin="$work/fakebin"
mkdir -p "$fakebin"
cat > "$fakebin/curl" <<'SH'
#!/bin/sh
out=
url=
while [ $# -gt 0 ]; do
    case "$1" in
        -o|--output)
            [ $# -ge 2 ] || { echo 'fake curl: missing output' >&2; exit 2; }
            out=$2
            shift 2
            ;;
        https://*)
            url=$1
            shift
            ;;
        *) shift ;;
    esac
done
[ -n "$out" ] || { echo 'fake curl: missing -o' >&2; exit 2; }
[ -n "$url" ] || { echo 'fake curl: missing URL' >&2; exit 2; }
prefix='https://github.com/abhishekash/agenturm/releases/download/'
case "$url" in
    "$prefix"*) ;;
    *) echo "fake curl: unexpected URL $url" >&2; exit 22 ;;
esac
source_path="${FAKE_RELEASE_MIRROR}/${url#"$prefix"}"
[ -f "$source_path" ] || { echo "fake curl: missing $source_path" >&2; exit 22; }
cp "$source_path" "$out"
SH
chmod 755 "$fakebin/curl"

formula_download_index=0
while IFS=$'\t' read -r url expected; do
    formula_download_index=$((formula_download_index + 1))
    downloaded="$work/formula-download-$formula_download_index"
    PATH="$fakebin:/usr/bin:/bin" FAKE_RELEASE_MIRROR="$mirror" curl -fsSL "$url" -o "$downloaded"
    [[ $(file_sha "$downloaded") == "$expected" ]] || fail "formula download digest mismatch for $url"
done < "$work/formula-pairs"
[[ $formula_download_index -eq 3 ]] || fail "expected three formula download checks"

linux_x86_digest=$(file_sha "$mirror/rust-v9.9.9/agenturm-9.9.9-linux-x86_64.tar.gz")
macos_digest=$(file_sha "$mirror/rust-v9.9.9/agenturm-9.9.9-macos-aarch64.tar.gz")
linux_arm_digest=$(file_sha "$mirror/rust-v9.9.9/agenturm-9.9.9-linux-aarch64.tar.gz")
awk -v version="9.9.9" -v macos="$macos_digest" -v x86_64="$linux_x86_digest" -v aarch64="$linux_arm_digest" '
    /^version=/ { print "version=" version; next }
    $0 ~ /^  macos-aarch64\) digest=/ { print "  macos-aarch64) digest=" macos ";;"; next }
    $0 ~ /^  linux-x86_64\) digest=/ { print "  linux-x86_64) digest=" x86_64 ";;"; next }
    $0 ~ /^  linux-aarch64\) digest=/ { print "  linux-aarch64) digest=" aarch64 ";;"; next }
    { print }
' "$bootstrap_src" > "$work/bootstrap-9.9.9.sh"
chmod 755 "$work/bootstrap-9.9.9.sh"
grep -Fq "  linux-x86_64) digest=$linux_x86_digest;;" "$work/bootstrap-9.9.9.sh" || fail "could not pin fixture bootstrap"
grep -Fq "  macos-aarch64) digest=$macos_digest;;" "$work/bootstrap-9.9.9.sh" || fail "could not pin fixture bootstrap macOS digest"

if [[ $(uname -s) == Linux && $(uname -m) == x86_64 ]]; then
    curl_home="$work/curl-home"
    curl_root="$work/curl-programs"
    curl_bin="$work/curl-bin"
    mkdir -p "$curl_home" "$curl_bin"
    HOME="$curl_home" AGENTURM_INSTALL_DIR="$curl_root" AGENTURM_BIN_DIR="$curl_bin" \
        PATH="$fakebin:/usr/bin:/bin" FAKE_RELEASE_MIRROR="$mirror" \
        bash "$work/bootstrap-9.9.9.sh" >/dev/null
    [[ $("$curl_bin/agenturm" --version) == "agenturm 9.9.9" ]] || fail "curl bootstrap installed the wrong fixture version"
    selected=$(readlink "$curl_bin/agenturm")
    assert_contains "$selected" "agenturm-9.9.9-linux-x86_64-$linux_x86_digest"
    grep -Fq $'agenturm-9.9.9-linux-x86_64.tar.gz\t'"$linux_x86_digest" "$work/formula-pairs" ||
        fail "formula and curl bootstrap digests differ"
    route_note="formula downloads and local curl bootstrap install match digest $linux_x86_digest"
else
    route_note="formula downloads match sidecars on $(uname -s) $(uname -m); host curl bootstrap fixture skipped"
fi

printf 'Verified release packaging and Homebrew formula staging: 18 negative cases, safe rerun no-op, downgrade/drift refusal, %s\n' "$route_note"
