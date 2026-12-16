#!/usr/bin/env bash
set -euo pipefail

if [[ $# -lt 1 || $# -gt 2 || $(uname -s) != Darwin || $(uname -m) != arm64 ]]; then
    echo "Usage on Apple Silicon macOS: $0 <current-archive.tar.gz> [previous-archive.tar.gz]" >&2
    exit 2
fi
current=$1
previous=${2:-}
version_from() {
    local filename=${1##*/}
    [[ $filename =~ ^agenturm-([0-9]+\.[0-9]+\.[0-9]+)-macos-aarch64\.tar\.gz$ ]] || return 1
    printf '%s\n' "${BASH_REMATCH[1]}"
}
current_version=$(version_from "$current") || { echo "Unexpected current archive name" >&2; exit 2; }
previous_version=
if [[ -n $previous ]]; then
    previous_version=$(version_from "$previous") || { echo "Unexpected previous archive name" >&2; exit 2; }
    [[ $current_version != "$previous_version" ]] || { echo "Archive versions must differ" >&2; exit 2; }
fi
archives=("$current")
[[ -z $previous ]] || archives+=("$previous")
for archive in "${archives[@]}"; do
    [[ -f $archive && ! -L $archive && -f $archive.sha256 && ! -L $archive.sha256 ]] ||
        { echo "Each archive requires a regular archive and checksum sidecar" >&2; exit 2; }
    directory=$(cd "$(dirname "$archive")" && pwd -P)
    (cd "$directory" && shasum -a 256 --check "$(basename "$archive").sha256")
    [[ $(wc -l < "$archive.sha256" | tr -d '[:space:]') == 1 ]] || { echo "Checksum sidecar must contain one line" >&2; exit 2; }
done

work=$(mktemp -d "${TMPDIR:-/tmp}/agenturm-macos-install.XXXXXXXX")
cleanup() { rm -rf "$work"; }
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
home="$work/user home"
empty_path="$work/empty executable path"
tmp="$work/tmp"
mkdir -p "$home" "$empty_path" "$tmp" "$work/current"
current_name=${current##*/}
current_bundle=${current_name%.tar.gz}
tar -xzf "$current" -C "$work/current" -- "$current_bundle"
current_installer="$work/current/$current_bundle/install-rust-macos.sh"
[[ -f $current_installer && ! -L $current_installer ]] || { echo "Current archive lacks install-rust-macos.sh" >&2; exit 1; }
if [[ -n $previous ]]; then
    previous_name=${previous##*/}
    previous_bundle=${previous_name%.tar.gz}
    mkdir "$work/previous"
    tar -xzf "$previous" -C "$work/previous" -- "$previous_bundle"
    previous_installer="$work/previous/$previous_bundle/install-rust-macos.sh"
    [[ -f $previous_installer && ! -L $previous_installer ]] || { echo "Previous archive lacks install-rust-macos.sh" >&2; exit 1; }
fi

bin_dir="$home/.local/bin"
mkdir -p "$bin_dir"
cat > "$bin_dir/agenturm" <<'SH'
#!/bin/sh
printf '%s\n' 'Existing Agenturm command'
SH
chmod 700 "$bin_dir/agenturm"
before=$(shasum -a 256 "$bin_dir/agenturm" | awk '{print $1}')
cat > "$bin_dir/other-command" <<'SH'
#!/bin/sh
printf '%s\n' 'Unrelated command'
SH
chmod 700 "$bin_dir/other-command"
other_before=$(shasum -a 256 "$bin_dir/other-command" | awk '{print $1}')
root="$home/Library/Application Support/Agenturm/Rust"
history="$root/history.sqlite"
mkdir -p "$root"
printf 'qualification-history-retained\n' > "$history"
unrelated="$root/operator-note.txt"
printf 'unrelated-install-file\n' > "$unrelated"
config="$home/Library/Application Support/Agenturm/config.toml"
printf 'operator-config-retained\n' > "$config"
history_hash=$(shasum -a 256 "$history" | awk '{print $1}')
unrelated_hash=$(shasum -a 256 "$unrelated" | awk '{print $1}')
config_hash=$(shasum -a 256 "$config" | awk '{print $1}')
launcher="$bin_dir/agenturm-rust"

preserved() {
    [[ $(shasum -a 256 "$history" | awk '{print $1}') == "$history_hash" ]]
    [[ $(shasum -a 256 "$unrelated" | awk '{print $1}') == "$unrelated_hash" ]]
    [[ $(shasum -a 256 "$config" | awk '{print $1}') == "$config_hash" ]]
    [[ $(shasum -a 256 "$bin_dir/agenturm" | awk '{print $1}') == "$before" ]]
    [[ $(shasum -a 256 "$bin_dir/other-command" | awk '{print $1}') == "$other_before" ]]
    [[ $(cat "$history") == qualification-history-retained ]]
    [[ $(cat "$unrelated") == unrelated-install-file ]]
    [[ $(cat "$config") == operator-config-retained ]]
    [[ $("$bin_dir/agenturm") == 'Existing Agenturm command' ]]
}

no_temp_leftovers() {
    [[ -z $(find "$root" -maxdepth 1 \( -name '.install.*' -o -name '.install-lock' \) -print 2>/dev/null) ]]
    [[ -z $(find "$bin_dir" -maxdepth 1 \( -name '.agenturm-rust-link*' -o -name '.agenturm.*' \) -print 2>/dev/null) ]]
    [[ -z $(find "$tmp" -mindepth 1 -print 2>/dev/null) ]]
}

verify_selected() {
    local expected=$1 release
    release="$root/releases/agenturm-$expected-macos-aarch64"
    [[ -L $launcher && $(readlink "$launcher") == "$release/bin/agenturm" ]]
    [[ $(env -i HOME="$home" PATH="$empty_path" "$launcher" --version) == "agenturm $expected" ]]
    local binary adapter executable actual
    for binary in agenturm agenturm-plugin-host agenturm-codex-harness agenturm-pi-harness \
        agenturm-claude-harness agenturm-kiro-harness agenturm-opencode-harness; do
        executable="$release/bin/$binary"
        [[ -f $executable && ! -L $executable && -x $executable ]]
    done
    for resource in LICENSE INSTALL.md install-rust-macos.sh agenturm-plugins.json release-metadata.json; do
        [[ -f $release/$resource && ! -L $release/$resource ]]
    done
    grep -q '"target": "aarch64-apple-darwin"' "$release/release-metadata.json"
    grep -q '"minimum_macos": "13.0"' "$release/release-metadata.json"
    [[ $(grep -o '"plugin_id"' "$release/agenturm-plugins.json" | wc -l | tr -d '[:space:]') == 5 ]]
    for adapter in codex pi claude kiro opencode; do
        executable="$release/bin/agenturm-$adapter-harness"
        actual=$(shasum -a 256 "$executable" | awk '{print $1}')
        sed 's/[[:space:]]//g' "$release/agenturm-plugins.json" |
            grep -F "\"adapter\":\"bin/agenturm-$adapter-harness\"" |
            grep -Fq "\"sha256\":\"$actual\""
    done
    preserved
    no_temp_leftovers
}

if [[ -n $previous ]]; then
    output=$(HOME="$home" TMPDIR="$tmp" bash "$previous_installer" install \
        --version "$previous_version" --archive "$previous" --checksum "$previous.sha256")
    printf '%s\n' "$output" | grep -Fq "export PATH=\"$bin_dir:\$PATH\""
    verify_selected "$previous_version"

    # A broken upgrade must leave the working install selected and untouched.
    bad_checksum="$work/bad-current.sha256"
    printf '%064d  agenturm-%s-macos-aarch64.tar.gz\n' 0 "$current_version" > "$bad_checksum"
    if HOME="$home" TMPDIR="$tmp" bash "$current_installer" update \
        --version "$current_version" --archive "$current" --checksum "$bad_checksum" >/dev/null 2>&1; then
        echo "Broken checksum upgrade unexpectedly succeeded" >&2
        exit 1
    fi
    verify_selected "$previous_version"
    [[ ! -e $root/releases/agenturm-$current_version-macos-aarch64 ]]

    output=$(HOME="$home" TMPDIR="$tmp" bash "$current_installer" update \
        --version "$current_version" --archive "$current" --checksum "$current.sha256")
    printf '%s\n' "$output" | grep -Fq "export PATH=\"$bin_dir:\$PATH\""
    verify_selected "$current_version"
    [[ -d $root/releases/agenturm-$previous_version-macos-aarch64 ]]

    # Repeating an update of the selected version is idempotent and retains history.
    output=$(PATH="$bin_dir:$PATH" HOME="$home" TMPDIR="$tmp" bash "$current_installer" update \
        --version "$current_version" --archive "$current" --checksum "$current.sha256")
    if printf '%s\n' "$output" | grep -Fq 'export PATH='; then
        echo "PATH guidance printed when launcher directory is already on PATH" >&2
        exit 1
    fi
    verify_selected "$current_version"

    # Roll back to the previous version, then forward again through recorded state.
    rollback_output=$(HOME="$home" TMPDIR="$tmp" bash "$current_installer" rollback)
    printf '%s\n' "$rollback_output" | grep -Fq "Rolled back Agenturm Rust to $previous_version"
    verify_selected "$previous_version"
    rollback_output=$(HOME="$home" TMPDIR="$tmp" bash "$current_installer" rollback)
    printf '%s\n' "$rollback_output" | grep -Fq "Rolled back Agenturm Rust to $current_version"
    verify_selected "$current_version"
else
    output=$(HOME="$home" TMPDIR="$tmp" bash "$current_installer" install \
        --version "$current_version" --archive "$current" --checksum "$current.sha256")
    printf '%s\n' "$output" | grep -Fq "export PATH=\"$bin_dir:\$PATH\""
    verify_selected "$current_version"

    output=$(PATH="$bin_dir:$PATH" HOME="$home" TMPDIR="$tmp" bash "$current_installer" install \
        --version "$current_version" --archive "$current" --checksum "$current.sha256")
    if printf '%s\n' "$output" | grep -Fq 'export PATH='; then
        echo "PATH guidance printed when launcher directory is already on PATH" >&2
        exit 1
    fi
    verify_selected "$current_version"
fi

HOME="$home" TMPDIR="$tmp" bash "$current_installer" uninstall
[[ ! -e $launcher && ! -L $launcher ]]
[[ ! -e $root/releases && ! -L $root/releases ]]
[[ ! -e $root/.managed-by-agenturm-rust-macos && ! -L $root/.managed-by-agenturm-rust-macos ]]
[[ ! -e $root/.installer-state && ! -L $root/.installer-state ]]
preserved
no_temp_leftovers
if [[ -n $previous ]]; then
    printf 'Verified direct-download install and upgrade %s -> %s, broken-upgrade preservation, repeated install, rollback, launch without Python/toolchain, uninstall, retained history/config/unrelated files\n' \
        "$previous_version" "$current_version"
else
    printf 'Verified direct-download install %s, repeated install, launch without Python/toolchain, uninstall, retained history/config/unrelated files\n' "$current_version"
fi
