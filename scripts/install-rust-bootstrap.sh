#!/usr/bin/env bash
# Install the complete prebuilt Agenturm bundle. No Python or Rust required.
#
# Release archive/checksum contract (also used by Homebrew and release automation):
#   tag:      rust-v<version>
#   archive:  agenturm-<version>-<target>.tar.gz
#   sidecar:  agenturm-<version>-<target>.tar.gz.sha256
#             one line: <64 lowercase hex>  <archive filename>\n
#   URL:      https://github.com/abhishekash/agenturm/releases/download/rust-v<version>/<archive>
#   targets:  macos-aarch64, linux-x86_64, linux-aarch64
#   layout:   closed inventory rooted at agenturm-<version>-<target>/ with
#             LICENSE, INSTALL.md, agenturm-plugins.json and bin/ executables.
#             macOS also carries install-rust-macos.sh and release-metadata.json.
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/abhishekash/agenturm/main/scripts/install-rust-bootstrap.sh | bash
#   install-rust-bootstrap.sh --rollback
#   install-rust-bootstrap.sh --help
if [ -z "${BASH_VERSION:-}" ]; then
  printf 'error: bash 3.2 or newer is required\n' >&2
  exit 1
fi
set -euo pipefail
umask 077

fail() { printf 'error: %s\n' "$*" >&2; exit 1; }
usage() {
  cat <<'HELP'
Usage:
  install-rust-bootstrap.sh
  install-rust-bootstrap.sh --rollback
  install-rust-bootstrap.sh --help

Installs the pinned Agenturm release into
  ${AGENTURM_INSTALL_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/agenturm}
and selects it at ${AGENTURM_BIN_DIR:-$HOME/.local/bin}/agenturm.
No Python, Rust, sudo, Apple ID, or signing credentials are required.
Re-running the installer upgrades in place. --rollback restores the previously
selected managed release, or the previous launcher displaced by a first install.
HELP
}

action=install
case "${1:-}" in
  -h|--help|help) usage; exit 0;;
  --rollback|rollback)
    action=rollback
    shift
    ;;
  '') ;;
  *) usage >&2; exit 2;;
esac
[[ $# -eq 0 ]] || { usage >&2; exit 2; }

os=$(uname -s)
arch=$(uname -m)
case "$os:$arch" in
  Darwin:arm64)
    target=macos-aarch64
    command -v sw_vers >/dev/null 2>&1 || fail 'sw_vers is required'
    macos_version=$(sw_vers -productVersion) || fail 'could not determine macOS version'
    macos_major=${macos_version%%.*}
    [[ $macos_major =~ ^[0-9]+$ ]] || fail 'could not determine macOS version'
    (( macos_major >= 13 )) || fail 'macOS 13 or newer is required'
    ;;
  Darwin:*) fail 'Apple Silicon is required; Intel Macs and Rosetta are unsupported';;
  Linux:x86_64|Linux:amd64) target=linux-x86_64;;
  Linux:aarch64|Linux:arm64) target=linux-aarch64;;
  *) fail "unsupported platform: $os $arch";;
esac

# Keep release pins in one place. The digest is the SHA-256 of the final archive.
version=0.3.30
case "$target" in
  macos-aarch64) digest=d52db233e22c0c93c922c776140f812301ce3b85255ea7e7b27ade0541e535e4;;
  linux-x86_64) digest=ffe00b442444712b7cb31442f8f524c9995b344fbf47383fe6ee13a8d33fff09;;
  linux-aarch64) digest=c167400faefc6f58b24d51d73712fa48b38b5966836265234f38753f1c39aa09;;
esac

if [[ $target == macos-* ]]; then
  binaries='agenturm agenturm-plugin-host agenturm-codex-harness agenturm-pi-harness agenturm-claude-harness agenturm-kiro-harness agenturm-opencode-harness'
  resources='LICENSE INSTALL.md install-rust-macos.sh agenturm-plugins.json release-metadata.json'
else
  binaries='agenturm agenturm-plugin-host agenturm-connector agenturm-storage-service agenturm-codex-harness agenturm-pi-harness agenturm-claude-harness agenturm-kiro-harness agenturm-opencode-harness'
  resources='LICENSE INSTALL.md agenturm-plugins.json'
fi
adapters='codex pi claude kiro opencode'

for tool in mktemp awk readlink find sort cmp diff wc sed grep tr; do
  command -v "$tool" >/dev/null 2>&1 || fail "$tool is required"
done
if command -v sha256sum >/dev/null 2>&1; then
  checksum() { sha256sum "$1" | awk '{print $1}'; }
else
  command -v shasum >/dev/null 2>&1 || fail 'shasum or sha256sum is required'
  checksum() { shasum -a 256 "$1" | awk '{print $1}'; }
fi

home=${HOME:?HOME is required}
[[ $home == /* && $home != *[[:cntrl:]]* ]] || fail 'HOME must be an absolute path'
root=${AGENTURM_INSTALL_DIR:-"${XDG_DATA_HOME:-$home/.local/share}/agenturm"}
bin_dir=${AGENTURM_BIN_DIR:-"$home/.local/bin"}
for path in "$root" "$bin_dir"; do
  [[ $path == /* && $path != / && $path != *[[:cntrl:]]* ]] || fail 'installation directories must be absolute paths below /'
done
launcher="$bin_dir/agenturm"
state="$root/.agenturm-curl-state"
release_name_re='^agenturm-([0-9]+\.[0-9]+\.[0-9]+)-(linux-x86_64|linux-aarch64|macos-aarch64)-[0-9a-f]{64}$'
backup_prefix='agenturm.before-rust.'

work=
link_stage=
new_release=
created_backup=
state_old=
state_existed=no
state_changed=no
committed=no
new_target=
root_created=no
releases_created=no
bin_created=no
cleanup() {
  local status=$?
  if [[ $committed != yes && -n $new_target && -L $launcher ]]; then
    if [[ $(readlink "$launcher" 2>/dev/null || true) == "$new_target" ]]; then
      committed=yes
    fi
  fi
  if [[ $committed != yes ]]; then
    if [[ -n $new_release && -d $new_release && ! -L $new_release ]]; then
      rm -rf "$new_release" 2>/dev/null || true
    fi
    if [[ -n $created_backup && ( -e $created_backup || -L $created_backup ) ]]; then
      rm -f "$created_backup" 2>/dev/null || true
    fi
    if [[ $state_changed == yes ]]; then
      if [[ $state_existed == yes && -n $state_old && -f $state_old ]]; then
        mv -f "$state_old" "$state" 2>/dev/null || cp -p "$state_old" "$state" 2>/dev/null || true
      elif [[ $state_existed == no ]]; then
        rm -f "$state" 2>/dev/null || true
      fi
    fi
  fi
  if [[ -n $link_stage && -d $link_stage && ! -L $link_stage ]]; then
    rm -rf "$link_stage" 2>/dev/null || true
  fi
  if [[ -n $work && -d $work && ! -L $work ]]; then
    rm -rf "$work" 2>/dev/null || true
  fi
  if [[ $committed != yes ]]; then
    if [[ $releases_created == yes && -n $root ]]; then
      rmdir "$root/releases" 2>/dev/null || true
    fi
    if [[ $root_created == yes && -n $root ]]; then
      rmdir "$root" 2>/dev/null || true
    fi
    if [[ $bin_created == yes && -n $bin_dir ]]; then
      rmdir "$bin_dir" 2>/dev/null || true
    fi
  fi
  return "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

print_path_guidance() {
  case ":$PATH:" in
    *":$bin_dir:"*) ;;
    *) printf 'Add to your shell profile: export PATH="%s:$PATH"\n' "$bin_dir" ;;
  esac
}

validate_state_file() {
  local lines header current_line kind_line value_line current_value kind value
  [[ -f $state && ! -L $state && -O $state ]] || fail 'installer state file is not a regular file owned by you'
  lines=$(wc -l < "$state" | tr -d '[:space:]')
  [[ $lines == 4 ]] || fail 'installer state file is invalid'
  header=$(sed -n '1p' "$state")
  current_line=$(sed -n '2p' "$state")
  kind_line=$(sed -n '3p' "$state")
  value_line=$(sed -n '4p' "$state")
  [[ $header == agenturm-curl-state-v1 ]] || fail 'installer state file is invalid'
  case "$current_line" in 'current '*) current_value=${current_line#current };; *) fail 'installer state file is invalid';; esac
  case "$kind_line" in 'previous_kind '*) kind=${kind_line#previous_kind };; *) fail 'installer state file is invalid';; esac
  case "$value_line" in 'previous_value '*) value=${value_line#previous_value };; *) fail 'installer state file is invalid';; esac
  [[ $current_value =~ $release_name_re ]] || fail 'installer state file is invalid'
  case "$kind" in
    release) [[ $value =~ $release_name_re ]] || fail 'installer state file is invalid';;
    backup) [[ $value != */* && $value == "$backup_prefix"* ]] || fail 'installer state file is invalid';;
    none) [[ $value == none ]] || fail 'installer state file is invalid';;
    *) fail 'installer state file is invalid';;
  esac
  state_current=$current_value
  state_prev_kind=$kind
  state_prev_value=$value
}

validate_release() {
  local release_name=$1 release_dir release_version release_target binary executable digest_actual
  [[ $release_name =~ $release_name_re ]] || fail "invalid release reference: $release_name"
  release_version=${BASH_REMATCH[1]}
  release_target=${BASH_REMATCH[2]}
  [[ $release_target == "$target" ]] || fail "release target does not match this machine: $release_target"
  release_dir="$root/releases/$release_name"
  [[ -d $release_dir && ! -L $release_dir && -O $release_dir ]] || fail "release directory is missing or not owned by you: $release_name"
  [[ -d $release_dir/bin && ! -L $release_dir/bin && -O $release_dir/bin ]] || fail "release bin directory is missing or not owned by you: $release_name"
  [[ -z $(find "$release_dir" -type l -print) ]] || fail "release contains a symbolic link: $release_name"
  for binary in $binaries; do
    executable="$release_dir/bin/$binary"
    [[ -f $executable && ! -L $executable && -x $executable ]] || fail "release is missing executable $binary: $release_name"
  done
  for resource in $resources; do
    [[ -f $release_dir/$resource && ! -L $release_dir/$resource ]] || fail "release is missing file $resource: $release_name"
  done
  [[ $("$release_dir/bin/agenturm" --version 2>/dev/null) == "agenturm $release_version" ]] || fail "release cannot run or reports the wrong version: $release_name"
  for adapter in $adapters; do
    executable="$release_dir/bin/agenturm-$adapter-harness"
    digest_actual=$(checksum "$executable")
    sed 's/[[:space:]]//g' "$release_dir/agenturm-plugins.json" > "$work/validate-catalog" 2>/dev/null || fail "release catalog is unreadable: $release_name"
    grep -Fq "\"adapter\":\"bin/agenturm-$adapter-harness\"" "$work/validate-catalog" || fail "release catalog is missing adapter: $adapter"
    grep -F "\"adapter\":\"bin/agenturm-$adapter-harness\"" "$work/validate-catalog" | grep -Fq "\"sha256\":\"$digest_actual\"" || fail "release adapter digest mismatch: $adapter"
  done
}

run_rollback() {
  [[ -d $root && ! -L $root && -O $root ]] || fail "no managed installation at $root"
  [[ -d $bin_dir && ! -L $bin_dir && -O $bin_dir && -w $bin_dir ]] || fail "launcher directory is not owned by you and writable: $bin_dir"
  [[ -f $state && ! -L $state && -O $state ]] || fail "no previous installation is recorded for $root"
  validate_state_file
  [[ -L $launcher ]] || fail "launcher is not a managed symbolic link: $launcher"
  [[ $(readlink "$launcher") == "$root/releases/$state_current/bin/agenturm" ]] || fail 'launcher does not select the recorded release'
  work=$(mktemp -d "$root/.install.XXXXXXXX")
  state_existed=yes
  state_old="$work/state.previous"
  cp -p "$state" "$state_old"

  case "$state_prev_kind" in
    release)
      validate_release "$state_prev_value"
      target_binary="$root/releases/$state_prev_value/bin/agenturm"
      link_stage=$(mktemp -d "$bin_dir/.agenturm.XXXXXXXX")
      ln -s "$target_binary" "$link_stage/launcher"
      next_state="$work/state.next"
      printf 'agenturm-curl-state-v1\ncurrent %s\nprevious_kind release\nprevious_value %s\n' \
        "$state_prev_value" "$state_current" > "$next_state"
      chmod 600 "$next_state"
      state_changed=yes
      mv -f "$next_state" "$state"
      new_target="$target_binary"
      mv -f "$link_stage/launcher" "$launcher"
      committed=yes
      printf 'Rolled back Agenturm to %s. Run: agenturm\n' "$state_prev_value"
      print_path_guidance
      ;;
    backup)
      backup_name=$state_prev_value
      backup_path="$bin_dir/$backup_name"
      [[ ( -f $backup_path && ! -L $backup_path ) || -L $backup_path ]] || fail "previous launcher backup is missing: $backup_name"
      [[ $backup_path != *..* ]] || fail 'invalid previous launcher backup'
      link_stage=$(mktemp -d "$bin_dir/.agenturm.XXXXXXXX")
      if [[ -L $backup_path ]]; then
        ln -s "$(readlink "$backup_path")" "$link_stage/launcher"
      else
        [[ -O $backup_path ]] || fail 'previous launcher backup is not owned by you'
        cp -p "$backup_path" "$link_stage/launcher"
      fi
      mv -f "$link_stage/launcher" "$launcher"
      committed=yes
      rm -f "$state" "$backup_path"
      printf 'Restored previous launcher: %s\n' "$launcher"
      ;;
    none) fail 'no previous installation is available to roll back';;
  esac
}

if [[ $action == rollback ]]; then
  run_rollback
  exit 0
fi

for tool in curl tar; do
  command -v "$tool" >/dev/null 2>&1 || fail "$tool is required"
done
if [[ $target == macos-* ]]; then
  command -v lipo >/dev/null 2>&1 || fail 'lipo is required'
fi
[[ ! -L $root && ! -L $bin_dir ]] || fail 'installation directories must not be symbolic links'
[[ ! -L $root/releases ]] || fail 'release directory must not be a symbolic link'
if [[ ! -e $root ]]; then root_created=yes; fi
if [[ ! -e $root/releases ]]; then releases_created=yes; fi
if [[ ! -e $bin_dir ]]; then bin_created=yes; fi
mkdir -p "$root/releases" "$bin_dir"
[[ -d $root && ! -L $root && -O $root && -w $root ]] || fail 'installation directory must be owned by you and writable'
[[ -d $root/releases && ! -L $root/releases && -O $root/releases && -w $root/releases ]] || fail 'release directory must be owned by you and writable'
[[ -d $bin_dir && ! -L $bin_dir && -O $bin_dir && -w $bin_dir ]] || fail 'launcher directory must be owned by you and writable'

state_existed=no
if [[ -e $state || -L $state ]]; then
  validate_state_file
  state_existed=yes
fi

name="agenturm-$version-$target"
archive="$name.tar.gz"
url="https://github.com/abhishekash/agenturm/releases/download/rust-v$version/$archive"
work=$(mktemp -d "$root/.install.XXXXXXXX")
printf 'Installing Agenturm %s (%s)\n' "$version" "$target"
if ! curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 -fsSL --retry 3 \
  --connect-timeout 15 --max-time 300 --max-filesize 104857600 "$url" -o "$work/$archive"; then
  fail "could not download $archive"
fi
[[ $(wc -c < "$work/$archive" | tr -d '[:space:]') -le 104857600 ]] || fail 'downloaded archive exceeds the 100 MiB limit'
[[ $(checksum "$work/$archive") == "$digest" ]] || fail 'downloaded archive failed SHA-256 verification'

expected="$work/expected"
{
  printf '%s/\n%s/bin/\n' "$name" "$name"
  for resource in $resources; do printf '%s/%s\n' "$name" "$resource"; done
  for binary in $binaries; do printf '%s/bin/%s\n' "$name" "$binary"; done
} | LC_ALL=C sort > "$expected"
if ! tar -tzf "$work/$archive" | LC_ALL=C sort > "$work/members"; then
  fail 'downloaded archive is not a valid tar.gz bundle'
fi
cmp -s "$expected" "$work/members" || fail 'archive does not contain the expected closed bundle inventory'
if ! tar -tvzf "$work/$archive" | awk 'substr($0,1,1) != "-" && substr($0,1,1) != "d" { bad=1 } END { exit bad }'; then
  fail 'archive contains links or special files'
fi
mkdir "$work/extract"
if ! tar -xzf "$work/$archive" -C "$work/extract" "$name"; then
  fail 'could not extract the archive bundle'
fi
bundle="$work/extract/$name"
[[ -d $bundle && ! -L $bundle ]] || fail 'archive bundle directory is missing'
[[ -z $(find "$bundle" -type l -print) ]] || fail 'archive contains symbolic links'
for binary in $binaries; do
  executable="$bundle/bin/$binary"
  [[ -f $executable && ! -L $executable && -x $executable ]] || fail "archive is missing executable $binary"
done
for resource in $resources; do
  [[ -f $bundle/$resource && ! -L $bundle/$resource ]] || fail "archive is missing file $resource"
done
if [[ $target == macos-* ]]; then
  metadata="$bundle/release-metadata.json"
  grep -Eq '"target"[[:space:]]*:[[:space:]]*"aarch64-apple-darwin"' "$metadata" || fail 'archive metadata target is not Apple Silicon macOS'
  grep -Eq '"architectures"[[:space:]]*:[[:space:]]*\[[[:space:]]*"arm64"[[:space:]]*\]' "$metadata" || fail 'archive metadata architecture is not arm64'
  grep -Eq '"minimum_macos"[[:space:]]*:[[:space:]]*"13\.0"' "$metadata" || fail 'archive metadata requires unsupported macOS version'
  for binary in $binaries; do
    executable="$bundle/bin/$binary"
    [[ $(lipo -archs "$executable") == arm64 ]] || fail 'archive contains a non-Apple-Silicon executable'
  done
fi
sed 's/[[:space:]]//g' "$bundle/agenturm-plugins.json" > "$work/catalog.compact"
[[ $(grep -o '"plugin_id"' "$work/catalog.compact" | wc -l | tr -d '[:space:]') == 5 ]] || fail 'archive plugin catalog does not contain five adapters'
for adapter in $adapters; do
  executable="$bundle/bin/agenturm-$adapter-harness"
  digest_actual=$(checksum "$executable")
  grep -Eq "\"plugin_id\":\"example\\.rust-$adapter-harness\"" "$work/catalog.compact" || fail "archive plugin catalog is missing $adapter adapter"
  grep -F "\"adapter\":\"bin/agenturm-$adapter-harness\"" "$work/catalog.compact" | grep -Fq "\"sha256\":\"$digest_actual\"" || fail "archive adapter digest mismatch: $adapter"
done
reported=$("$bundle/bin/agenturm" --version 2>/dev/null) || fail 'this Agenturm binary cannot run on your system'
[[ $reported == "agenturm $version" ]] || fail 'this Agenturm binary cannot run on your system or reports the wrong version'

release_name="$name-$digest"
release="$root/releases/$release_name"
bundle_binary="$release/bin/agenturm"
if [[ -e $release || -L $release ]]; then
  [[ -d $release && ! -L $release && -O $release ]] || fail 'existing release directory is not owned by you'
  [[ -d $release/bin && ! -L $release/bin && -O $release/bin ]] || fail 'existing release bin directory is not owned by you'
  [[ -z $(find "$release" -type l -print) ]] || fail 'existing release contains a symbolic link; remove it and retry'
  diff -qr "$bundle" "$release" >/dev/null 2>&1 || fail 'existing release differs from the verified bundle; remove it and retry'
  for binary in $binaries; do
    installed="$release/bin/$binary"
    [[ -f $installed && ! -L $installed && -x $installed ]] || fail "existing release executable is not a regular executable file: $binary"
  done
else
  new_release="$release"
  mv "$bundle" "$release"
fi

launcher_present=no
old_release_name=
if [[ -e $launcher || -L $launcher ]]; then
  launcher_present=yes
fi
if [[ $launcher_present == yes ]]; then
  if [[ -L $launcher ]]; then
    old_link=$(readlink "$launcher")
    case "$old_link" in
      "$root/releases/"*/bin/agenturm)
        old_relative=${old_link#"$root/releases/"}
        old_candidate=${old_relative%/bin/agenturm}
        if [[ $old_candidate =~ $release_name_re && -d $root/releases/$old_candidate && ! -L $root/releases/$old_candidate ]]; then
          old_release_name=$old_candidate
        fi
        ;;
    esac
  else
    [[ ! -d $launcher && -O $launcher ]] || fail 'existing agenturm command is not owned by you'
  fi
fi

if [[ -L $launcher && $(readlink "$launcher") == "$bundle_binary" ]]; then
  printf 'Installed Agenturm %s. Run: agenturm\n' "$version"
  print_path_guidance
  exit 0
fi

prev_kind=none
prev_value=none
if [[ $launcher_present == yes ]]; then
  stamp=$(date +%s)
  backup_name="$backup_prefix$stamp.$$"
  backup="$bin_dir/$backup_name"
  counter=1
  while [[ -e $backup || -L $backup ]]; do
    backup_name="$backup_prefix$stamp.$$.$counter"
    backup="$bin_dir/$backup_name"
    counter=$((counter + 1))
  done
  created_backup=$backup
  if [[ -L $launcher ]]; then
    ln -s "$(readlink "$launcher")" "$backup" || fail 'could not preserve the previous launcher'
  else
    cp -p "$launcher" "$backup" || fail 'could not preserve the previous launcher'
  fi
  if [[ -n $old_release_name ]]; then
    prev_kind=release
    prev_value=$old_release_name
  else
    prev_kind=backup
    prev_value=$backup_name
  fi
fi

link_stage=$(mktemp -d "$bin_dir/.agenturm.XXXXXXXX")
ln -s "$bundle_binary" "$link_stage/launcher"
state_old="$work/state.previous"
if [[ $state_existed == yes ]]; then
  cp -p "$state" "$state_old"
fi
printf 'agenturm-curl-state-v1\ncurrent %s\nprevious_kind %s\nprevious_value %s\n' \
  "$release_name" "$prev_kind" "$prev_value" > "$work/state.next"
chmod 600 "$work/state.next"
state_changed=yes
mv -f "$work/state.next" "$state"
new_target="$bundle_binary"
mv -f "$link_stage/launcher" "$launcher"
committed=yes
if [[ -n $created_backup ]]; then
  printf 'Saved previous launcher: %s\n' "$created_backup"
fi
printf 'Installed Agenturm %s. Run: agenturm\n' "$version"
print_path_guidance
