#!/usr/bin/env bash
set -euo pipefail

host_os=$(uname -s)
host_arch=$(uname -m)
work=$(mktemp -d "${TMPDIR:-/tmp}/agenturm-curl-check.XXXXXXXX")
cleanup() { rm -rf "$work"; }
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
script_dir=$(cd "$(dirname "$0")" && pwd -P)
bootstrap_src="$script_dir/install-rust-bootstrap.sh"
macos_installer_src="$script_dir/install-rust-macos.sh"
fail() { printf 'error: verification failed: %s\n' "$*" >&2; exit 1; }
dbg() { :; }

if command -v sha256sum >/dev/null 2>&1; then
    file_sha() { sha256sum "$1" | awk '{print $1}'; }
else
    command -v shasum >/dev/null 2>&1 || fail "sha256sum or shasum is required"
    file_sha() { shasum -a 256 "$1" | awk '{print $1}'; }
fi

case "$host_os:$host_arch" in
    Darwin:arm64) host_target=macos-aarch64 ;;
    Linux:x86_64|Linux:amd64) host_target=linux-x86_64 ;;
    Linux:aarch64|Linux:arm64) host_target=linux-aarch64 ;;
    *) fail "unsupported verification host: $host_os $host_arch" ;;
esac
expected_version=0.3.30
pinned_version=$(sed -n 's/^version=//p' "$bootstrap_src" | head -1)
[[ $pinned_version == "$expected_version" ]] || fail "bootstrap pinned version $pinned_version differs from expected $expected_version"

real_stat_cmd=$(command -v stat)
real_mv_cmd=$(command -v mv)
export D032_REAL_STAT="$real_stat_cmd"
real_mv_export="$real_mv_cmd"
if [[ $host_os == Darwin ]]; then
    host_darwin_flag=1
else
    host_darwin_flag=
fi

assert_contains() {
    case "$1" in *"$2"*) ;; *) fail "expected '$1' to contain '$2'" ;; esac
}
assert_not_contains() {
    case "$1" in *"$2"*) fail "expected '$1' not to contain '$2'" ;; esac
}
backup_count() {
    find "$1" -maxdepth 1 -name 'agenturm.before-rust.*' -print | wc -l | tr -d '[:space:]'
}
no_install_temp() {
    local root=$1 bin_dir=$2
    [[ -z $(find "$root" -maxdepth 1 \( -name '.install.*' -o -name '.install-lock' \) -print 2>/dev/null) ]] ||
        fail "temporary install files left in $root"
    [[ -z $(find "$bin_dir" -maxdepth 1 \( -name '.agenturm.*' -o -name '.agenturm-rust-link*' -o -name '.install*' \) -print 2>/dev/null) ]] ||
        fail "temporary launcher files left in $bin_dir"
}

# --- Real pinned curl install (network) -------------------------------------
real_home="$work/real user home"
real_root="$work/program files"
real_bin="$work/user commands"
real_state="$work/real state"
mkdir -p "$real_home/Library/Application Support/Agenturm/Rust" "$real_home/.config/agenturm" \
    "$real_root" "$real_bin" "$real_state"
real_history="$real_home/Library/Application Support/Agenturm/Rust/history.sqlite"
real_config="$real_home/.config/agenturm/config.toml"
real_unrelated="$real_root/operator-note.txt"
printf 'real-history-retained\n' > "$real_history"
printf 'real-config-retained\n' > "$real_config"
printf 'real-unrelated-retained\n' > "$real_unrelated"
real_history_hash=$(file_sha "$real_history")
real_config_hash=$(file_sha "$real_config")
real_unrelated_hash=$(file_sha "$real_unrelated")
chmod 775 "$real_bin"
printf '#!/bin/sh\nprintf "previous launcher\\n"\n' > "$real_bin/agenturm"
chmod 755 "$real_bin/agenturm"
real_preserved() {
    [[ $(file_sha "$real_history") == "$real_history_hash" ]]
    [[ $(file_sha "$real_config") == "$real_config_hash" ]]
    [[ $(file_sha "$real_unrelated") == "$real_unrelated_hash" ]]
}
real_output=$(HOME="$real_home" AGENTURM_INSTALL_DIR="$real_root" AGENTURM_BIN_DIR="$real_bin" \
    bash "$bootstrap_src")
assert_contains "$real_output" "export PATH=\"$real_bin:\$PATH\""
[[ $("$real_bin/agenturm" --version) == "agenturm $expected_version" ]]
[[ $(backup_count "$real_bin") == 1 ]]
real_backup_path=$(find "$real_bin" -maxdepth 1 -name 'agenturm.before-rust.*' -print)
[[ $("$real_backup_path") == 'previous launcher' ]]
real_selected=$(readlink "$real_bin/agenturm")
real_bundle=${real_selected%/bin/agenturm}
case "$real_selected" in
    "$real_root/releases/agenturm-$expected_version-$host_target-"*/bin/agenturm) ;;
    *) fail "unexpected real launcher target: $real_selected" ;;
esac
[[ -f $real_bundle/agenturm-plugins.json ]]
real_binaries='agenturm-plugin-host agenturm-codex-harness agenturm-pi-harness agenturm-claude-harness agenturm-kiro-harness agenturm-opencode-harness'
if [[ $host_target == linux-* ]]; then
    real_binaries="$real_binaries agenturm-connector agenturm-storage-service"
else
    [[ -f $real_bundle/release-metadata.json && -x $real_bundle/install-rust-macos.sh ]]
fi
for binary in $real_binaries; do
    [[ -x $real_bundle/bin/$binary ]] || fail "real bundle is missing executable $binary"
done
real_preserved
real_output=$(PATH="$real_bin:$PATH" HOME="$real_home" AGENTURM_INSTALL_DIR="$real_root" AGENTURM_BIN_DIR="$real_bin" \
    bash "$bootstrap_src")
assert_not_contains "$real_output" 'export PATH='
[[ $(readlink "$real_bin/agenturm") == "$real_selected" ]]
[[ $(backup_count "$real_bin") == 1 ]]
real_preserved
real_output=$(PATH="$real_bin:$PATH" HOME="$real_home" AGENTURM_INSTALL_DIR="$real_root" AGENTURM_BIN_DIR="$real_bin" \
    bash "$bootstrap_src" --rollback)
assert_contains "$real_output" 'Restored previous launcher'
[[ ! -L $real_bin/agenturm && -f $real_bin/agenturm && $("$real_bin/agenturm") == 'previous launcher' ]]
[[ $(backup_count "$real_bin") == 0 ]]
real_preserved
printf 'Verified real pinned curl install, PATH guidance, repeat install, preserved files, and launcher rollback for %s\n' "$host_target"

# --- Synthetic fixture helpers ----------------------------------------------
empty_path="$work/empty executable path"
mkdir -p "$empty_path"

make_fake_curl() {
    local dest_dir=$1
    mkdir -p "$dest_dir"
    cat > "$dest_dir/curl" <<'SH'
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
        http://*|https://*)
            url=$1
            shift
            ;;
        *) shift ;;
    esac
done
[ -n "$out" ] || { echo 'fake curl: missing -o' >&2; exit 2; }
[ -n "$url" ] || { echo 'fake curl: missing URL' >&2; exit 2; }
if [ -n "${FAKE_CURL_LOG:-}" ]; then printf '%s\n' "$url" >> "$FAKE_CURL_LOG"; fi
if [ -n "${FAKE_CURL_FAIL:-}" ]; then exit 22; fi
case "$url" in
    https://github.com/abhishekash/agenturm/releases/download/*) ;;
    *) echo "fake curl: unexpected URL $url" >&2; exit 22 ;;
esac
relative=${url#https://github.com/abhishekash/agenturm/releases/download/}
[ -n "${FAKE_RELEASE_MIRROR:-}" ] || { echo 'fake curl: mirror not set' >&2; exit 22; }
source_path="${FAKE_RELEASE_MIRROR}/$relative"
if [ ! -f "$source_path" ]; then exit 22; fi
if [ -n "${FAKE_CURL_TRUNCATE:-}" ]; then
    head -c "$FAKE_CURL_TRUNCATE" "$source_path" > "$out"
else
    cp "$source_path" "$out"
fi
SH
    chmod 755 "$dest_dir/curl"
}

make_fake_lipo_vtool() {
    local dest_dir=$1
    mkdir -p "$dest_dir"
    cat > "$dest_dir/lipo" <<'SH'
#!/bin/sh
case "${1:-}" in
    -archs) printf '%s\n' "${FAKE_LIPO_ARCHS:-arm64}"; exit 0 ;;
esac
exit 0
SH
    cat > "$dest_dir/vtool" <<'SH'
#!/bin/sh
case "${1:-}" in
    -show-build)
        printf 'Load command 1\n      cmd LC_BUILD_VERSION\n  minos %s\n' "${FAKE_VTOOL_MINOS:-13.0}"
        exit 0
        ;;
esac
exit 0
SH
    chmod 755 "$dest_dir/lipo" "$dest_dir/vtool"
}

make_fake_darwin_tools() {
    local dest_dir=$1
    make_fake_curl "$dest_dir"
    make_fake_lipo_vtool "$dest_dir"
    cat > "$dest_dir/uname" <<'SH'
#!/bin/sh
case "${1:-}" in
    -s) printf '%s\n' "${FAKE_UNAME_S:-Darwin}" ;;
    -m) printf '%s\n' "${FAKE_UNAME_M:-arm64}" ;;
    *) printf '%s\n' "${FAKE_UNAME_S:-Darwin}" ;;
esac
SH
    cat > "$dest_dir/sw_vers" <<'SH'
#!/bin/sh
case "${1:-}" in
    -productVersion) printf '%s\n' "${FAKE_MACOS_VERSION:-13.6}" ;;
    *) printf 'ProductName:\tmacOS\nProductVersion:\t%s\n' "${FAKE_MACOS_VERSION:-13.6}" ;;
esac
SH
    cat > "$dest_dir/stat" <<'SH'
#!/bin/sh
if [ -n "${D032_HOST_DARWIN:-}" ]; then
    exec "$D032_REAL_STAT" "$@"
fi
if [ "${1:-}" = "-f" ] && [ "${2:-}" = "%u" ] && [ $# -ge 3 ]; then
    exec "$D032_REAL_STAT" -c %u -- "$3"
fi
exec "$D032_REAL_STAT" "$@"
SH
    chmod 755 "$dest_dir/uname" "$dest_dir/sw_vers" "$dest_dir/stat"
}

forbidden_bin="$work/forbidden-bin"
mkdir -p "$forbidden_bin"
for blocked in sudo security codesign osascript; do
    cat > "$forbidden_bin/$blocked" <<'SH'
#!/bin/sh
if [ -n "${D032_FORBIDDEN_LOG:-}" ]; then printf '%s %s\n' "${0##*/}" "$*" >> "$D032_FORBIDDEN_LOG"; fi
exit 97
SH
    chmod 755 "$forbidden_bin/$blocked"
done

interrupt_bin="$work/interrupt-bin"
mkdir -p "$interrupt_bin"
cat > "$interrupt_bin/mv" <<'SH'
#!/usr/bin/env bash
"$D032_REAL_MV" "$@"
status=$?
if [ -n "${D032_INTERRUPT_AFTER_RELEASE_MV:-}" ]; then
    last=
    for last in "$@"; do :; done
    case "$last" in
        */releases/*)
            if [ ! -e "$D032_INTERRUPT_AFTER_RELEASE_MV" ]; then
                : > "$D032_INTERRUPT_AFTER_RELEASE_MV"
                kill -TERM "$PPID" 2>/dev/null || true
            fi
            ;;
    esac
fi
exit "$status"
SH
chmod 755 "$interrupt_bin/mv"
export D032_REAL_MV="$real_mv_export"

create_synthetic_archive() {
    local out_dir=$1 version=$2 target=$3 mutation=${4:-good}
    local name="agenturm-$version-$target"
    local build_root bundle reported_version metadata_target metadata_arch
    local binaries resources binary executable adapter digest sep
    mkdir -p "$out_dir" "$work/synthetic-builds"
    build_root=$(mktemp -d "$work/synthetic-builds/build.XXXXXXXX")
    bundle="$build_root/$name"
    mkdir -p "$bundle/bin"
    if [[ $mutation == wrong_version ]]; then reported_version=9.9.9; else reported_version=$version; fi
    cat > "$bundle/bin/agenturm" <<SCRIPT
#!/bin/sh
if [ "\${1:-}" = "--version" ]; then
    printf 'agenturm %s\\n' "$reported_version"
    exit 0
fi
printf 'synthetic agenturm %s\\n' "$reported_version"
SCRIPT
    chmod 755 "$bundle/bin/agenturm"
    if [[ $target == macos-* ]]; then
        binaries='agenturm-plugin-host agenturm-codex-harness agenturm-pi-harness agenturm-claude-harness agenturm-kiro-harness agenturm-opencode-harness'
        resources='LICENSE INSTALL.md install-rust-macos.sh agenturm-plugins.json release-metadata.json'
    else
        binaries='agenturm-plugin-host agenturm-connector agenturm-storage-service agenturm-codex-harness agenturm-pi-harness agenturm-claude-harness agenturm-kiro-harness agenturm-opencode-harness'
        resources='LICENSE INSTALL.md agenturm-plugins.json'
    fi
    for binary in $binaries; do
        if [[ $mutation == missing_adapter && $binary == agenturm-kiro-harness ]]; then
            continue
        fi
        cat > "$bundle/bin/$binary" <<SCRIPT
#!/bin/sh
printf 'synthetic $binary $version\\n'
SCRIPT
        chmod 755 "$bundle/bin/$binary"
    done
    printf 'Synthetic Agenturm license %s\n' "$version" > "$bundle/LICENSE"
    printf '# Synthetic Agenturm install notes %s\n' "$version" > "$bundle/INSTALL.md"
    if [[ $target == macos-* ]]; then
        cp "$macos_installer_src" "$bundle/install-rust-macos.sh"
        chmod 755 "$bundle/install-rust-macos.sh"
        if [[ $mutation == wrong_arch ]]; then
            metadata_target=x86_64-apple-darwin
            metadata_arch=x86_64
        else
            metadata_target=aarch64-apple-darwin
            metadata_arch=arm64
        fi
        cat > "$bundle/release-metadata.json" <<JSON
{
  "schema_version": 1,
  "target": "$metadata_target",
  "architectures": ["$metadata_arch"],
  "minimum_macos": "13.0",
  "distribution": "direct-github-release",
  "signature": "unsigned",
  "notarization": "none",
  "integrity": "HTTPS download plus SHA-256 sidecar",
  "collection_mode": "foreground-cockpit",
  "unsupported": ["x86_64-apple-darwin", "Rosetta", "systemd", "managed-background-service", "Linux-only-process-inspection", "workspace-backup-restore", "private-content-capture"]
}
JSON
    fi
    {
        printf '{"version":1,"plugins":[\n'
        sep=
        for adapter in codex pi claude kiro opencode; do
            executable="bin/agenturm-$adapter-harness"
            if [[ -f $bundle/$executable ]]; then
                digest=$(file_sha "$bundle/$executable")
            else
                digest=0000000000000000000000000000000000000000000000000000000000000000
            fi
            printf '%s{"plugin_id":"example.rust-%s-harness","adapter":"%s","sha256":"%s","protocol":1,"features":["source-adapter/1","configured-root/1"],"observation_format":"agenturm-observations/1","discovery":{"namespace":"%s"}}' \
                "$sep" "$adapter" "$executable" "$digest" "$adapter"
            sep=$',\n'
        done
        printf '\n]}\n'
    } > "$bundle/agenturm-plugins.json"
    rm -f "$out_dir/$name.tar.gz" "$out_dir/$name.tar.gz.sha256"
    (cd "$build_root" && tar -czf "$out_dir/$name.tar.gz" "$name")
    printf '%s  %s\n' "$(file_sha "$out_dir/$name.tar.gz")" "$name.tar.gz" > "$out_dir/$name.tar.gz.sha256"
    rm -rf "$build_root"
}

make_bootstrap_copy() {
    local version=$1 digest=$2 target=$3 dest=$4
    awk -v version="$version" -v digest="$digest" -v target="$target" '
        /^version=/ { print "version=" version; next }
        $0 ~ "^  " target "\\) digest=" { print "  " target ") digest=" digest ";;"; next }
        { print }
    ' "$bootstrap_src" > "$dest"
    chmod 755 "$dest"
    grep -Fq "  $target) digest=$digest;;" "$dest" || fail "could not patch synthetic bootstrap for $target"
}

check_bundle_tree() {
    local launcher=$1 expected=$2 target=$3 home_dir=$4 empty=$5
    local selected bundle binary adapter executable actual resources
    [[ -L $launcher ]] || fail "launcher is not a symlink: $launcher"
    selected=$(readlink "$launcher")
    bundle=${selected%/bin/agenturm}
    [[ $(env -i HOME="$home_dir" PATH="$empty" "$launcher" --version) == "agenturm $expected" ]] ||
        fail "launcher reports wrong version; expected agenturm $expected"
    if [[ $target == macos-* ]]; then
        local binaries='agenturm-agenturm-placeholder'
        binaries='agenturm-plugin-host agenturm-codex-harness agenturm-pi-harness agenturm-claude-harness agenturm-kiro-harness agenturm-opencode-harness'
        resources='LICENSE INSTALL.md install-rust-macos.sh agenturm-plugins.json release-metadata.json'
        grep -Eq '"target"[[:space:]]*:[[:space:]]*"aarch64-apple-darwin"' "$bundle/release-metadata.json" ||
            fail 'selected macOS bundle metadata target is wrong'
        grep -Eq '"minimum_macos"[[:space:]]*:[[:space:]]*"13\.0"' "$bundle/release-metadata.json" ||
            fail 'selected macOS bundle metadata minimum_macos is wrong'
    else
        binaries='agenturm-plugin-host agenturm-connector agenturm-storage-service agenturm-codex-harness agenturm-pi-harness agenturm-claude-harness agenturm-kiro-harness agenturm-opencode-harness'
        resources='LICENSE INSTALL.md agenturm-plugins.json'
    fi
    for binary in $binaries; do
        executable="$bundle/bin/$binary"
        [[ -f $executable && ! -L $executable && -x $executable ]] || fail "bundle missing executable $binary"
    done
    for resource in $resources; do
        [[ -f $bundle/$resource && ! -L $bundle/$resource ]] || fail "bundle missing file $resource"
    done
    [[ $(grep -o '"plugin_id"' "$bundle/agenturm-plugins.json" | wc -l | tr -d '[:space:]') == 5 ]] ||
        fail 'bundle catalog does not contain five adapters'
    for adapter in codex pi claude kiro opencode; do
        executable="$bundle/bin/agenturm-$adapter-harness"
        actual=$(file_sha "$executable")
        sed 's/[[:space:]]//g' "$bundle/agenturm-plugins.json" |
            grep -F "\"adapter\":\"bin/agenturm-$adapter-harness\"" |
            grep -Fq "\"sha256\":\"$actual\"" || fail "bundle catalog digest mismatch for $adapter"
    done
}

# --- Host-target synthetic bootstrap mirror suite ---------------------------
host_syn_home="$work/host syn home"
host_syn_root="$work/host syn prefix/program files"
host_syn_bin="$work/host syn prefix/user commands"
host_syn_mirror="$work/host syn mirror"
host_syn_tmp="$work/host syn tmp"
mkdir -p "$host_syn_home/Library/Application Support/Agenturm/Rust" "$host_syn_home/.config/agenturm" \
    "$host_syn_root" "$host_syn_bin" "$host_syn_mirror" "$host_syn_tmp"
host_history="$host_syn_home/Library/Application Support/Agenturm/Rust/history.sqlite"
host_config="$host_syn_home/.config/agenturm/config.toml"
host_unrelated="$host_syn_root/operator-note.txt"
printf 'host-history-retained\n' > "$host_history"
printf 'host-config-retained\n' > "$host_config"
printf 'host-unrelated-retained\n' > "$host_unrelated"
host_history_hash=$(file_sha "$host_history")
host_config_hash=$(file_sha "$host_config")
host_unrelated_hash=$(file_sha "$host_unrelated")
printf '#!/bin/sh\nprintf "host previous launcher\\n"\n' > "$host_syn_bin/agenturm"
chmod 755 "$host_syn_bin/agenturm"
host_fake_bin="$work/host fake bin"
mkdir -p "$host_fake_bin"
make_fake_curl "$host_fake_bin"
make_fake_lipo_vtool "$host_fake_bin"
host_curl_log="$work/host curl.log"
: > "$host_curl_log"
host_preserved() {
    [[ $(file_sha "$host_history") == "$host_history_hash" ]]
    [[ $(file_sha "$host_config") == "$host_config_hash" ]]
    [[ $(file_sha "$host_unrelated") == "$host_unrelated_hash" ]]
    [[ $(cat "$host_history") == 'host-history-retained' ]]
    [[ $(cat "$host_config") == 'host-config-retained' ]]
    [[ $(cat "$host_unrelated") == 'host-unrelated-retained' ]]
}
run_host_bootstrap() {
    local path_value=$1 mirror=$2 script=$3
    shift 3
    HOME="$host_syn_home" AGENTURM_INSTALL_DIR="$host_syn_root" AGENTURM_BIN_DIR="$host_syn_bin" \
        TMPDIR="$host_syn_tmp" PATH="$path_value" \
        FAKE_RELEASE_MIRROR="$mirror" FAKE_CURL_LOG="$host_curl_log" \
        FAKE_CURL_FAIL="${TEST_CURL_FAIL:-}" \
        D032_FORBIDDEN_LOG="$work/forbidden-host.log" D032_REAL_STAT="$D032_REAL_STAT" \
        D032_HOST_DARWIN="$host_darwin_flag" \
        bash "$script" "$@"
}

mkdir -p "$host_syn_mirror/rust-v1.0.0" "$host_syn_mirror/rust-v2.0.0"
create_synthetic_archive "$host_syn_mirror/rust-v1.0.0" 1.0.0 "$host_target" good
create_synthetic_archive "$host_syn_mirror/rust-v2.0.0" 2.0.0 "$host_target" good
host_v1_digest=$(file_sha "$host_syn_mirror/rust-v1.0.0/agenturm-1.0.0-$host_target.tar.gz")
host_v2_digest=$(file_sha "$host_syn_mirror/rust-v2.0.0/agenturm-2.0.0-$host_target.tar.gz")
host_bs1="$work/host-bootstrap-1.0.0.sh"
host_bs2="$work/host-bootstrap-2.0.0.sh"
make_bootstrap_copy 1.0.0 "$host_v1_digest" "$host_target" "$host_bs1"
make_bootstrap_copy 2.0.0 "$host_v2_digest" "$host_target" "$host_bs2"

host_path="$host_fake_bin:/usr/bin:/bin"
host_output=$(run_host_bootstrap "$host_path" "$host_syn_mirror" "$host_bs1")
assert_contains "$host_output" "export PATH=\"$host_syn_bin:\$PATH\""
check_bundle_tree "$host_syn_bin/agenturm" 1.0.0 "$host_target" "$host_syn_home" "$empty_path"
[[ $(readlink "$host_syn_bin/agenturm") == "$host_syn_root/releases/agenturm-1.0.0-$host_target-$host_v1_digest/bin/agenturm" ]]
[[ $(backup_count "$host_syn_bin") == 1 ]]
host_backup_path=$(find "$host_syn_bin" -maxdepth 1 -name 'agenturm.before-rust.*' -print)
[[ $("$host_backup_path") == 'host previous launcher' ]]
host_preserved
no_install_temp "$host_syn_root" "$host_syn_bin"

host_output=$(run_host_bootstrap "$host_syn_bin:$host_path" "$host_syn_mirror" "$host_bs1")
assert_not_contains "$host_output" 'export PATH='
[[ $(readlink "$host_syn_bin/agenturm") == "$host_syn_root/releases/agenturm-1.0.0-$host_target-$host_v1_digest/bin/agenturm" ]]
[[ $(backup_count "$host_syn_bin") == 1 ]]
host_preserved
no_install_temp "$host_syn_root" "$host_syn_bin"

host_release_listing=$(find "$host_syn_root/releases" -mindepth 1 -maxdepth 1 -print | LC_ALL=C sort)
host_state_hash=$(file_sha "$host_syn_root/.agenturm-curl-state")
host_assert_still_v1() {
    check_bundle_tree "$host_syn_bin/agenturm" 1.0.0 "$host_target" "$host_syn_home" "$empty_path"
    host_preserved
    no_install_temp "$host_syn_root" "$host_syn_bin"
    [[ $(file_sha "$host_syn_root/.agenturm-curl-state") == "$host_state_hash" ]]
    [[ $(find "$host_syn_root/releases" -mindepth 1 -maxdepth 1 -print | LC_ALL=C sort) == "$host_release_listing" ]]
}
TEST_CURL_FAIL=1
if run_host_bootstrap "$host_path" "$host_syn_mirror" "$host_bs2" >/dev/null 2>&1; then
    fail 'bootstrap accepted a failed download'
fi
TEST_CURL_FAIL=
host_assert_still_v1
[[ ! -s $work/forbidden-host.log ]] || { [[ ! -e $work/forbidden-host.log ]] || fail 'bootstrap invoked a forbidden command'; }
host_bad_root="$work/host bad mirrors"
mkdir -p "$host_bad_root/truncated/rust-v2.0.0" "$host_bad_root/missing/rust-v2.0.0" "$host_bad_root/wrong-version/rust-v2.0.0" "$host_bad_root/corrupt/rust-v2.0.0"
cp "$host_syn_mirror/rust-v2.0.0/agenturm-2.0.0-$host_target.tar.gz" "$host_bad_root/corrupt/rust-v2.0.0/"
head -c 512 "$host_syn_mirror/rust-v2.0.0/agenturm-2.0.0-$host_target.tar.gz" > "$host_bad_root/truncated/rust-v2.0.0/agenturm-2.0.0-$host_target.tar.gz"
truncated_digest=$(file_sha "$host_bad_root/truncated/rust-v2.0.0/agenturm-2.0.0-$host_target.tar.gz")
make_bootstrap_copy 2.0.0 "$truncated_digest" "$host_target" "$work/host-bootstrap-truncated.sh"
create_synthetic_archive "$host_bad_root/missing/rust-v2.0.0" 2.0.0 "$host_target" missing_adapter
missing_digest=$(file_sha "$host_bad_root/missing/rust-v2.0.0/agenturm-2.0.0-$host_target.tar.gz")
make_bootstrap_copy 2.0.0 "$missing_digest" "$host_target" "$work/host-bootstrap-missing.sh"
create_synthetic_archive "$host_bad_root/wrong-version/rust-v2.0.0" 2.0.0 "$host_target" wrong_version
wrongver_digest=$(file_sha "$host_bad_root/wrong-version/rust-v2.0.0/agenturm-2.0.0-$host_target.tar.gz")
make_bootstrap_copy 2.0.0 "$wrongver_digest" "$host_target" "$work/host-bootstrap-wrong-version.sh"
# Corrupt the archive bytes after computing a pinned digest for the good copy.
make_bootstrap_copy 2.0.0 "$host_v2_digest" "$host_target" "$work/host-bootstrap-corrupt.sh"
printf 'x' >> "$host_bad_root/corrupt/rust-v2.0.0/agenturm-2.0.0-$host_target.tar.gz"
wrong_checksum_digest=0000000000000000000000000000000000000000000000000000000000000000
make_bootstrap_copy 2.0.0 "$wrong_checksum_digest" "$host_target" "$work/host-bootstrap-wrong-checksum.sh"

if run_host_bootstrap "$host_path" "$host_syn_mirror" "$work/host-bootstrap-wrong-checksum.sh" >/dev/null 2>&1; then
    fail 'bootstrap accepted a wrong pinned checksum'
fi
host_assert_still_v1
if run_host_bootstrap "$host_path" "$host_bad_root/corrupt" "$work/host-bootstrap-corrupt.sh" >/dev/null 2>&1; then
    fail 'bootstrap accepted a corrupted archive'
fi
host_assert_still_v1
if run_host_bootstrap "$host_path" "$host_bad_root/truncated" "$work/host-bootstrap-truncated.sh" >/dev/null 2>&1; then
    fail 'bootstrap accepted a truncated archive with a matching checksum'
fi
host_assert_still_v1
if run_host_bootstrap "$host_path" "$host_bad_root/missing" "$work/host-bootstrap-missing.sh" >/dev/null 2>&1; then
    fail 'bootstrap accepted an archive missing an adapter'
fi
host_assert_still_v1
if run_host_bootstrap "$host_path" "$host_bad_root/wrong-version" "$work/host-bootstrap-wrong-version.sh" >/dev/null 2>&1; then
    fail 'bootstrap accepted an archive with the wrong --version'
fi
host_assert_still_v1
[[ $(find "$host_syn_root/releases" -mindepth 1 -maxdepth 1 -print | LC_ALL=C sort) == "$host_release_listing" ]]

host_interrupt_marker="$work/host interrupt marker"
rm -f "$host_interrupt_marker"
if env HOME="$host_syn_home" AGENTURM_INSTALL_DIR="$host_syn_root" AGENTURM_BIN_DIR="$host_syn_bin" \
    TMPDIR="$host_syn_tmp" PATH="$interrupt_bin:$host_path" \
    FAKE_RELEASE_MIRROR="$host_syn_mirror" FAKE_CURL_LOG="$host_curl_log" \
    D032_FORBIDDEN_LOG="$work/forbidden-host.log" D032_REAL_STAT="$D032_REAL_STAT" \
    D032_HOST_DARWIN="$host_darwin_flag" D032_INTERRUPT_AFTER_RELEASE_MV="$host_interrupt_marker" \
    bash "$host_bs2" >/dev/null 2>&1; then
    fail 'interrupted bootstrap upgrade unexpectedly succeeded'
fi
[[ -f $host_interrupt_marker ]] || fail 'interrupted upgrade did not reach the release rename'
host_assert_still_v1
[[ $(find "$host_syn_root/releases" -mindepth 1 -maxdepth 1 -print | LC_ALL=C sort) == "$host_release_listing" ]]
[[ $(backup_count "$host_syn_bin") == 1 ]] || fail 'interrupted upgrade left an extra launcher backup'

host_output=$(run_host_bootstrap "$host_path" "$host_syn_mirror" "$host_bs2")
assert_contains "$host_output" "export PATH=\"$host_syn_bin:\$PATH\""
check_bundle_tree "$host_syn_bin/agenturm" 2.0.0 "$host_target" "$host_syn_home" "$empty_path"
[[ -d $host_syn_root/releases/agenturm-1.0.0-$host_target-$host_v1_digest ]]
host_preserved
no_install_temp "$host_syn_root" "$host_syn_bin"

: > "$host_curl_log"
host_output=$(run_host_bootstrap "$host_path" "$host_syn_mirror" "$host_bs2" --rollback)
assert_contains "$host_output" 'Rolled back Agenturm to'
[[ ! -s $host_curl_log ]] || fail 'bootstrap rollback unexpectedly attempted a download'
check_bundle_tree "$host_syn_bin/agenturm" 1.0.0 "$host_target" "$host_syn_home" "$empty_path"
host_preserved
no_install_temp "$host_syn_root" "$host_syn_bin"
host_output=$(run_host_bootstrap "$host_path" "$host_syn_mirror" "$host_bs2" --rollback)
assert_contains "$host_output" 'Rolled back Agenturm to'
[[ ! -s $host_curl_log ]] || fail 'second bootstrap rollback unexpectedly attempted a download'
check_bundle_tree "$host_syn_bin/agenturm" 2.0.0 "$host_target" "$host_syn_home" "$empty_path"
host_preserved
no_install_temp "$host_syn_root" "$host_syn_bin"
[[ ! -s $work/forbidden-host.log ]] || { [[ ! -e $work/forbidden-host.log ]] || fail 'bootstrap invoked a forbidden command'; }
printf 'Verified synthetic host bootstrap mirror (%s): fresh, repeat, wrong/truncated checksum, missing adapter, wrong version, interrupted upgrade, upgrade %s -> %s, rollback, retained history/config/unrelated files\n' \
    "$host_target" 1.0.0 2.0.0

# --- macOS bootstrap dispatch synthetic suite (fake Darwin tools) -----------
darwin_fake_bin="$work/darwin fake bin"
mkdir -p "$darwin_fake_bin"
make_fake_darwin_tools "$darwin_fake_bin"
mac_boot_home="$work/mac boot home"
mac_boot_root="$work/mac boot prefix/program files"
mac_boot_bin="$work/mac boot prefix/user commands"
mac_boot_mirror="$work/mac boot mirror"
mac_boot_tmp="$work/mac boot tmp"
mkdir -p "$mac_boot_home" "$mac_boot_root" "$mac_boot_bin" "$mac_boot_mirror" "$mac_boot_tmp"
printf 'mac-boot-history\n' > "$mac_boot_home/history.keep"
mac_boot_history_hash=$(file_sha "$mac_boot_home/history.keep")
mac_boot_curl_log="$work/mac boot curl.log"
: > "$mac_boot_curl_log"
run_mac_bootstrap() {
    local path_value=$1 mirror=$2 script=$3
    shift 3
    env HOME="$mac_boot_home" AGENTURM_INSTALL_DIR="$mac_boot_root" AGENTURM_BIN_DIR="$mac_boot_bin" \
        TMPDIR="$mac_boot_tmp" PATH="$path_value" \
        FAKE_RELEASE_MIRROR="$mirror" FAKE_CURL_LOG="$mac_boot_curl_log" \
        FAKE_CURL_FAIL="${TEST_CURL_FAIL:-}" \
        D032_REAL_STAT="$D032_REAL_STAT" D032_HOST_DARWIN="$host_darwin_flag" \
        D032_FORBIDDEN_LOG="$work/forbidden-macboot.log" \
        FAKE_UNAME_S="${TEST_UNAME_S:-Darwin}" FAKE_UNAME_M="${TEST_UNAME_M:-arm64}" \
        FAKE_MACOS_VERSION="${TEST_MACOS_VERSION:-13.6}" \
        FAKE_LIPO_ARCHS="${TEST_LIPO_ARCHS:-arm64}" \
        FAKE_VTOOL_MINOS="${TEST_VTOOL_MINOS:-13.0}" \
        bash "$script" "$@"
}
mkdir -p "$mac_boot_mirror/rust-v1.0.0" "$mac_boot_mirror/rust-v2.0.0" "$work/mac boot bad/wrong-arch/rust-v2.0.0" "$work/mac boot bad/missing/rust-v2.0.0"
create_synthetic_archive "$mac_boot_mirror/rust-v1.0.0" 1.0.0 macos-aarch64 good
create_synthetic_archive "$mac_boot_mirror/rust-v2.0.0" 2.0.0 macos-aarch64 good
create_synthetic_archive "$work/mac boot bad/wrong-arch/rust-v2.0.0" 2.0.0 macos-aarch64 wrong_arch
create_synthetic_archive "$work/mac boot bad/missing/rust-v2.0.0" 2.0.0 macos-aarch64 missing_adapter
mac_boot_v1_digest=$(file_sha "$mac_boot_mirror/rust-v1.0.0/agenturm-1.0.0-macos-aarch64.tar.gz")
mac_boot_v2_digest=$(file_sha "$mac_boot_mirror/rust-v2.0.0/agenturm-2.0.0-macos-aarch64.tar.gz")
mac_boot_wrong_arch_digest=$(file_sha "$work/mac boot bad/wrong-arch/rust-v2.0.0/agenturm-2.0.0-macos-aarch64.tar.gz")
mac_boot_missing_digest=$(file_sha "$work/mac boot bad/missing/rust-v2.0.0/agenturm-2.0.0-macos-aarch64.tar.gz")
make_bootstrap_copy 1.0.0 "$mac_boot_v1_digest" macos-aarch64 "$work/mac-boot-bootstrap-v1.sh"
make_bootstrap_copy 2.0.0 "$mac_boot_v2_digest" macos-aarch64 "$work/mac-boot-bootstrap-v2.sh"
make_bootstrap_copy 2.0.0 "$mac_boot_wrong_arch_digest" macos-aarch64 "$work/mac-boot-bootstrap-wrong-arch.sh"
make_bootstrap_copy 2.0.0 "$mac_boot_missing_digest" macos-aarch64 "$work/mac-boot-bootstrap-missing.sh"
mac_boot_path="$darwin_fake_bin:/usr/bin:/bin"

TEST_UNAME_M=x86_64
if run_mac_bootstrap "$mac_boot_path" "$mac_boot_mirror" "$work/mac-boot-bootstrap-v1.sh" >/dev/null 2>&1; then
    fail 'bootstrap accepted Intel macOS'
fi
TEST_UNAME_M=arm64
TEST_MACOS_VERSION=12.7
if run_mac_bootstrap "$mac_boot_path" "$mac_boot_mirror" "$work/mac-boot-bootstrap-v1.sh" >/dev/null 2>&1; then
    fail 'bootstrap accepted macOS 12'
fi
TEST_MACOS_VERSION=13.6

mac_boot_output=$(run_mac_bootstrap "$mac_boot_path" "$mac_boot_mirror" "$work/mac-boot-bootstrap-v1.sh")
assert_contains "$mac_boot_output" "export PATH=\"$mac_boot_bin:\$PATH\""
check_bundle_tree "$mac_boot_bin/agenturm" 1.0.0 macos-aarch64 "$mac_boot_home" "$empty_path"
[[ $(readlink "$mac_boot_bin/agenturm") == "$mac_boot_root/releases/agenturm-1.0.0-macos-aarch64-$mac_boot_v1_digest/bin/agenturm" ]]
[[ $(file_sha "$mac_boot_home/history.keep") == "$mac_boot_history_hash" ]]
no_install_temp "$mac_boot_root" "$mac_boot_bin"
TEST_CURL_FAIL=1
if run_mac_bootstrap "$mac_boot_path" "$mac_boot_mirror" "$work/mac-boot-bootstrap-v2.sh" >/dev/null 2>&1; then
    fail 'macOS bootstrap accepted a failed download'
fi
TEST_CURL_FAIL=
check_bundle_tree "$mac_boot_bin/agenturm" 1.0.0 macos-aarch64 "$mac_boot_home" "$empty_path"
no_install_temp "$mac_boot_root" "$mac_boot_bin"
if run_mac_bootstrap "$mac_boot_path" "$work/mac boot bad/wrong-arch" "$work/mac-boot-bootstrap-wrong-arch.sh" >/dev/null 2>&1; then
    fail 'macOS bootstrap accepted an archive with wrong-architecture metadata'
fi
check_bundle_tree "$mac_boot_bin/agenturm" 1.0.0 macos-aarch64 "$mac_boot_home" "$empty_path"
if run_mac_bootstrap "$mac_boot_path" "$work/mac boot bad/missing" "$work/mac-boot-bootstrap-missing.sh" >/dev/null 2>&1; then
    fail 'macOS bootstrap accepted an archive missing an adapter'
fi
check_bundle_tree "$mac_boot_bin/agenturm" 1.0.0 macos-aarch64 "$mac_boot_home" "$empty_path"
TEST_LIPO_ARCHS=x86_64
if run_mac_bootstrap "$mac_boot_path" "$mac_boot_mirror" "$work/mac-boot-bootstrap-v2.sh" >/dev/null 2>&1; then
    fail 'macOS bootstrap accepted a non-arm64 executable'
fi
TEST_LIPO_ARCHS=arm64
check_bundle_tree "$mac_boot_bin/agenturm" 1.0.0 macos-aarch64 "$mac_boot_home" "$empty_path"
mac_boot_output=$(run_mac_bootstrap "$mac_boot_path" "$mac_boot_mirror" "$work/mac-boot-bootstrap-v2.sh")
check_bundle_tree "$mac_boot_bin/agenturm" 2.0.0 macos-aarch64 "$mac_boot_home" "$empty_path"
mac_boot_output=$(run_mac_bootstrap "$mac_boot_path" "$mac_boot_mirror" "$work/mac-boot-bootstrap-v2.sh" --rollback)
assert_contains "$mac_boot_output" 'Rolled back Agenturm to'
check_bundle_tree "$mac_boot_bin/agenturm" 1.0.0 macos-aarch64 "$mac_boot_home" "$empty_path"
[[ $(file_sha "$mac_boot_home/history.keep") == "$mac_boot_history_hash" ]]
no_install_temp "$mac_boot_root" "$mac_boot_bin"
[[ ! -e $work/forbidden-macboot.log || ! -s $work/forbidden-macboot.log ]] || fail 'macOS bootstrap invoked a forbidden command'
printf 'Verified synthetic macOS arm64 bootstrap dispatch: platform errors, metadata/checksum/layout validation, wrong arch, missing adapter, upgrade, rollback\n'

# --- macOS direct installer synthetic suite (fake Darwin tools) --------------
mac_home="$work/mac direct home/user home"
mac_tmp="$work/mac direct tmp"
mac_root="$mac_home/Library/Application Support/Agenturm/Rust"
mac_bin="$mac_home/.local/bin"
mac_mirror="$work/mac release mirror"
mkdir -p "$mac_root" "$mac_bin" "$mac_tmp" "$mac_mirror/rust-v1.0.0" "$mac_mirror/rust-v2.0.0"
mac_history="$mac_root/history.sqlite"
mac_unrelated="$mac_root/unrelated.txt"
mac_config="$mac_home/Library/Application Support/Agenturm/config.toml"
printf 'mac-direct-history\n' > "$mac_history"
printf 'mac-direct-unrelated\n' > "$mac_unrelated"
printf 'mac-direct-config\n' > "$mac_config"
printf '#!/bin/sh\nprintf "existing agenturm\\n"\n' > "$mac_bin/agenturm"
chmod 755 "$mac_bin/agenturm"
mac_history_hash=$(file_sha "$mac_history")
mac_unrelated_hash=$(file_sha "$mac_unrelated")
mac_config_hash=$(file_sha "$mac_config")
mac_existing_hash=$(file_sha "$mac_bin/agenturm")
mac_curl_log="$work/mac direct curl.log"
mac_forbidden_log="$work/mac direct forbidden.log"
: > "$mac_curl_log"
: > "$mac_forbidden_log"
mac_preserved() {
    [[ $(file_sha "$mac_history") == "$mac_history_hash" ]]
    [[ $(file_sha "$mac_unrelated") == "$mac_unrelated_hash" ]]
    [[ $(file_sha "$mac_config") == "$mac_config_hash" ]]
    [[ $(file_sha "$mac_bin/agenturm") == "$mac_existing_hash" ]]
    [[ $(cat "$mac_history") == 'mac-direct-history' ]]
    [[ $(cat "$mac_unrelated") == 'mac-direct-unrelated' ]]
    [[ $(cat "$mac_config") == 'mac-direct-config' ]]
    [[ $("$mac_bin/agenturm") == 'existing agenturm' ]]
    [[ ! -s $mac_forbidden_log ]] || fail 'macOS installer invoked a forbidden command'
}
no_mac_temp() {
    no_install_temp "$mac_root" "$mac_bin"
    [[ -z $(find "$mac_tmp" -mindepth 1 -print 2>/dev/null) ]] || fail 'macOS installer left temporary download files'
}
mac_check_selected() {
    local expected=$1
    check_bundle_tree "$mac_bin/agenturm-rust" "$expected" macos-aarch64 "$mac_home" "$empty_path"
    [[ $(readlink "$mac_bin/agenturm-rust") == "$mac_root/releases/agenturm-$expected-macos-aarch64/bin/agenturm" ]]
    mac_preserved
    no_mac_temp
}

create_synthetic_archive "$mac_mirror/rust-v1.0.0" 1.0.0 macos-aarch64 good
create_synthetic_archive "$mac_mirror/rust-v2.0.0" 2.0.0 macos-aarch64 good
mac_v1="$mac_mirror/rust-v1.0.0/agenturm-1.0.0-macos-aarch64.tar.gz"
mac_v2="$mac_mirror/rust-v2.0.0/agenturm-2.0.0-macos-aarch64.tar.gz"
mkdir -p "$work/mac bad/truncated" "$work/mac bad/wrong-arch/rust-v2.0.0" \
    "$work/mac bad/missing/rust-v2.0.0" "$work/mac bad/wrong-version/rust-v2.0.0"
head -c 512 "$mac_v2" > "$work/mac bad/truncated/agenturm-2.0.0-macos-aarch64.tar.gz"
printf '%s  agenturm-2.0.0-macos-aarch64.tar.gz\n' \
    "$(file_sha "$work/mac bad/truncated/agenturm-2.0.0-macos-aarch64.tar.gz")" \
    > "$work/mac bad/truncated/agenturm-2.0.0-macos-aarch64.tar.gz.sha256"
create_synthetic_archive "$work/mac bad/wrong-arch/rust-v2.0.0" 2.0.0 macos-aarch64 wrong_arch
create_synthetic_archive "$work/mac bad/missing/rust-v2.0.0" 2.0.0 macos-aarch64 missing_adapter
create_synthetic_archive "$work/mac bad/wrong-version/rust-v2.0.0" 2.0.0 macos-aarch64 wrong_version
mac_bad_wrong_checksum_sidecar="$work/mac bad/wrong-checksum.sha256"
printf '%064d  agenturm-2.0.0-macos-aarch64.tar.gz\n' 0 > "$mac_bad_wrong_checksum_sidecar"
mac_bad_truncated_sidecar="$work/mac bad/truncated-checksum.sha256"
printf 'abc  agenturm-2.0.0-macos-aarch64.tar.gz\n' > "$mac_bad_truncated_sidecar"
mac_bad_wrong_name_sidecar="$work/mac bad/wrong-name.sha256"
printf '%s  agenturm-1.0.0-macos-aarch64.tar.gz\n' "$(file_sha "$mac_v2")" > "$mac_bad_wrong_name_sidecar"

TEST_UNAME_S=Darwin
TEST_UNAME_M=arm64
TEST_MACOS_VERSION=13.6
TEST_LIPO_ARCHS=arm64
TEST_VTOOL_MINOS=13.0
mac_default_path="$forbidden_bin:$darwin_fake_bin:/usr/bin:/bin"
run_mac_installer() {
    local path_value=$1
    shift
    env HOME="$mac_home" TMPDIR="$mac_tmp" PATH="$path_value" \
        FAKE_RELEASE_MIRROR="$mac_mirror" FAKE_CURL_LOG="$mac_curl_log" \
        FAKE_CURL_FAIL="${TEST_CURL_FAIL:-}" \
        D032_FORBIDDEN_LOG="$mac_forbidden_log" D032_REAL_STAT="$D032_REAL_STAT" \
        D032_HOST_DARWIN="$host_darwin_flag" \
        FAKE_UNAME_S="$TEST_UNAME_S" FAKE_UNAME_M="$TEST_UNAME_M" \
        FAKE_MACOS_VERSION="$TEST_MACOS_VERSION" FAKE_LIPO_ARCHS="$TEST_LIPO_ARCHS" \
        FAKE_VTOOL_MINOS="$TEST_VTOOL_MINOS" \
        bash "$macos_installer_src" "$@"
}

if command -v dash >/dev/null 2>&1; then
    if dash "$macos_installer_src" --help >/dev/null 2>&1; then
        fail 'macOS installer did not reject a non-bash shell'
    fi
fi
TEST_UNAME_S=Darwin TEST_UNAME_M=x86_64
if run_mac_installer "$mac_default_path" install --version 1.0.0 --archive "$mac_v1" --checksum "$mac_v1.sha256" >/dev/null 2>&1; then
    fail 'macOS installer accepted Intel macOS'
fi
TEST_UNAME_S=Darwin TEST_UNAME_M=arm64 TEST_MACOS_VERSION=12.7
if run_mac_installer "$mac_default_path" install --version 1.0.0 --archive "$mac_v1" --checksum "$mac_v1.sha256" >/dev/null 2>&1; then
    fail 'macOS installer accepted macOS 12'
fi
TEST_UNAME_S=Darwin TEST_UNAME_M=arm64 TEST_MACOS_VERSION=13.6

mac_output=$(run_mac_installer "$mac_default_path" install --version 1.0.0 --archive "$mac_v1" --checksum "$mac_v1.sha256")
assert_contains "$mac_output" "export PATH=\"$mac_bin:\$PATH\""
mac_check_selected 1.0.0
[[ -f $mac_root/.installer-state ]]
grep -Fq 'current agenturm-1.0.0-macos-aarch64' "$mac_root/.installer-state"
grep -Fq 'previous none' "$mac_root/.installer-state"
[[ ! -s $mac_curl_log ]] || fail 'local macOS install unexpectedly downloaded files'

mac_output=$(run_mac_installer "$mac_bin:$mac_default_path" install --version 1.0.0 --archive "$mac_v1" --checksum "$mac_v1.sha256")
assert_not_contains "$mac_output" 'export PATH='
mac_check_selected 1.0.0
grep -Fq 'previous none' "$mac_root/.installer-state"

# Broken upgrades and interrupted upgrade must preserve the working selection.
mac_baseline_state=$(file_sha "$mac_root/.installer-state")
mac_baseline_releases=$(find "$mac_root/releases" -mindepth 1 -maxdepth 1 -print | LC_ALL=C sort)
mac_assert_still_v1() {
    mac_check_selected 1.0.0
    [[ $(file_sha "$mac_root/.installer-state") == "$mac_baseline_state" ]]
    [[ $(find "$mac_root/releases" -mindepth 1 -maxdepth 1 -print | LC_ALL=C sort) == "$mac_baseline_releases" ]]
    [[ ! -s $mac_curl_log ]] || fail 'local failed upgrade unexpectedly downloaded files'
}
if run_mac_installer "$mac_default_path" update --version 2.0.0 --archive "$mac_v2" --checksum "$mac_bad_wrong_checksum_sidecar" >/dev/null 2>&1; then
    fail 'macOS installer accepted a wrong checksum sidecar'
fi
mac_assert_still_v1
if run_mac_installer "$mac_default_path" update --version 2.0.0 --archive "$mac_v2" --checksum "$mac_bad_truncated_sidecar" >/dev/null 2>&1; then
    fail 'macOS installer accepted a truncated checksum sidecar'
fi
mac_assert_still_v1
if run_mac_installer "$mac_default_path" update --version 2.0.0 --archive "$mac_v2" --checksum "$mac_bad_wrong_name_sidecar" >/dev/null 2>&1; then
    fail 'macOS installer accepted a checksum sidecar naming the wrong archive'
fi
mac_assert_still_v1
TEST_CURL_FAIL=1
if run_mac_installer "$mac_default_path" update --version 2.0.0 >/dev/null 2>&1; then
    fail 'macOS installer accepted a failed remote download'
fi
TEST_CURL_FAIL=
: > "$mac_curl_log"
mac_assert_still_v1
if run_mac_installer "$mac_default_path" update --version 2.0.0 \
    --archive "$work/mac bad/truncated/agenturm-2.0.0-macos-aarch64.tar.gz" \
    --checksum "$work/mac bad/truncated/agenturm-2.0.0-macos-aarch64.tar.gz.sha256" >/dev/null 2>&1; then
    fail 'macOS installer accepted a truncated archive with a matching checksum'
fi
mac_assert_still_v1
if run_mac_installer "$mac_default_path" update --version 2.0.0 \
    --archive "$work/mac bad/wrong-arch/rust-v2.0.0/agenturm-2.0.0-macos-aarch64.tar.gz" \
    --checksum "$work/mac bad/wrong-arch/rust-v2.0.0/agenturm-2.0.0-macos-aarch64.tar.gz.sha256" >/dev/null 2>&1; then
    fail 'macOS installer accepted an archive with wrong-architecture metadata'
fi
mac_assert_still_v1
if TEST_LIPO_ARCHS=x86_64 run_mac_installer "$mac_default_path" update --version 2.0.0 \
    --archive "$mac_v2" --checksum "$mac_v2.sha256" >/dev/null 2>&1; then
    fail 'macOS installer accepted a non-arm64 binary'
fi
mac_assert_still_v1
if run_mac_installer "$mac_default_path" update --version 2.0.0 \
    --archive "$work/mac bad/missing/rust-v2.0.0/agenturm-2.0.0-macos-aarch64.tar.gz" \
    --checksum "$work/mac bad/missing/rust-v2.0.0/agenturm-2.0.0-macos-aarch64.tar.gz.sha256" >/dev/null 2>&1; then
    fail 'macOS installer accepted an archive missing an adapter'
fi
mac_assert_still_v1
if run_mac_installer "$mac_default_path" update --version 2.0.0 \
    --archive "$work/mac bad/wrong-version/rust-v2.0.0/agenturm-2.0.0-macos-aarch64.tar.gz" \
    --checksum "$work/mac bad/wrong-version/rust-v2.0.0/agenturm-2.0.0-macos-aarch64.tar.gz.sha256" >/dev/null 2>&1; then
    fail 'macOS installer accepted an archive with the wrong --version'
fi
mac_assert_still_v1

mac_interrupt_marker="$work/mac interrupt marker"
rm -f "$mac_interrupt_marker"
if env HOME="$mac_home" TMPDIR="$mac_tmp" PATH="$interrupt_bin:$mac_default_path" \
    FAKE_RELEASE_MIRROR="$mac_mirror" FAKE_CURL_LOG="$mac_curl_log" \
    D032_FORBIDDEN_LOG="$mac_forbidden_log" D032_REAL_STAT="$D032_REAL_STAT" \
    D032_HOST_DARWIN="$host_darwin_flag" \
    FAKE_UNAME_S=Darwin FAKE_UNAME_M=arm64 FAKE_MACOS_VERSION=13.6 \
    FAKE_LIPO_ARCHS=arm64 FAKE_VTOOL_MINOS=13.0 \
    D032_INTERRUPT_AFTER_RELEASE_MV="$mac_interrupt_marker" \
    bash "$macos_installer_src" update --version 2.0.0 --archive "$mac_v2" --checksum "$mac_v2.sha256" \
    >/dev/null 2>&1; then
    fail 'interrupted macOS installer upgrade unexpectedly succeeded'
fi
[[ -f $mac_interrupt_marker ]] || fail 'interrupted macOS upgrade did not reach the release rename'
mac_assert_still_v1
[[ ! -e $mac_root/releases/agenturm-2.0.0-macos-aarch64 ]]

: > "$mac_curl_log"
mac_output=$(run_mac_installer "$mac_default_path" update --version 2.0.0)
assert_contains "$mac_output" "export PATH=\"$mac_bin:\$PATH\""
mac_check_selected 2.0.0
[[ -d $mac_root/releases/agenturm-1.0.0-macos-aarch64 ]]
[[ -s $mac_curl_log ]] || fail 'remote macOS update did not download using curl'
grep -Fxq "https://github.com/abhishekash/agenturm/releases/download/rust-v2.0.0/agenturm-2.0.0-macos-aarch64.tar.gz" "$mac_curl_log" ||
    fail 'remote macOS update did not fetch the expected archive URL'
grep -Fxq "https://github.com/abhishekash/agenturm/releases/download/rust-v2.0.0/agenturm-2.0.0-macos-aarch64.tar.gz.sha256" "$mac_curl_log" ||
    fail 'remote macOS update did not fetch the expected checksum URL'
grep -Fq 'previous agenturm-1.0.0-macos-aarch64' "$mac_root/.installer-state"

mac_output=$(run_mac_installer "$mac_default_path" rollback)
assert_contains "$mac_output" 'Rolled back Agenturm Rust to 1.0.0'
mac_check_selected 1.0.0
[[ -d $mac_root/releases/agenturm-2.0.0-macos-aarch64 ]]
mac_output=$(run_mac_installer "$mac_default_path" rollback --version 2.0.0)
assert_contains "$mac_output" 'Rolled back Agenturm Rust to 2.0.0'
mac_check_selected 2.0.0
mac_output=$(run_mac_installer "$mac_default_path" rollback)
assert_contains "$mac_output" 'Rolled back Agenturm Rust to 1.0.0'
mac_check_selected 1.0.0
mac_output=$(run_mac_installer "$mac_default_path" rollback --version 2.0.0)
assert_contains "$mac_output" 'Rolled back Agenturm Rust to 2.0.0'
mac_check_selected 2.0.0
printf 'Verified macOS direct installer: fresh, spaces in HOME/prefix, repeat install, PATH guidance, remote archive+sidecar download, rollback toggle and explicit --version rollback\n'

# Uninstall must remove only managed program files and preserve unrelated files.
printf 'release-dir-unrelated\n' > "$mac_root/releases/agenturm-2.0.0-macos-aarch64/operator-note.txt"
printf 'releases-unrelated\n' > "$mac_root/releases/unrelated.txt"
mac_output=$(run_mac_installer "$mac_default_path" uninstall)
[[ ! -e $mac_bin/agenturm-rust && ! -L $mac_bin/agenturm-rust ]]
[[ ! -e $mac_root/.managed-by-agenturm-rust-macos && ! -L $mac_root/.managed-by-agenturm-rust-macos ]]
[[ ! -e $mac_root/.installer-state && ! -L $mac_root/.installer-state ]]
[[ -f $mac_root/releases/agenturm-2.0.0-macos-aarch64/operator-note.txt ]]
[[ -f $mac_root/releases/unrelated.txt ]]
[[ ! -e $mac_root/releases/agenturm-1.0.0-macos-aarch64 ]]
[[ ! -e $mac_root/releases/agenturm-2.0.0-macos-aarch64/bin/agenturm ]]
mac_preserved
no_mac_temp
printf 'Verified macOS direct installer broken-upgrade preservation, truncated/wrong checksum, wrong arch, missing adapter, wrong version, interrupted upgrade cleanup, and uninstall retaining history/config/unrelated files\n'
printf 'Verified Agenturm curl installer scenarios for %s\n' "$host_target"
