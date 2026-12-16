#!/usr/bin/env bash
# Install, update, roll back or uninstall the direct-download Apple Silicon bundle.
#
# Release archive/checksum contract:
#   tag:      rust-v<version>
#   archive:  agenturm-<version>-macos-aarch64.tar.gz
#   sidecar:  agenturm-<version>-macos-aarch64.tar.gz.sha256
#             one line: <64 lowercase hex>  <archive filename>\n
#   URL:      https://github.com/abhishekash/agenturm/releases/download/rust-v<version>/<archive>
#   layout:   closed inventory rooted at agenturm-<version>-macos-aarch64/ with
#             LICENSE, INSTALL.md, install-rust-macos.sh, agenturm-plugins.json,
#             release-metadata.json and bin/ executables (agenturm,
#             agenturm-plugin-host and the five agenturm-<adapter>-harness files).
#   metadata: target aarch64-apple-darwin, architectures ["arm64"], minimum_macos "13.0",
#             unsigned / no notarization.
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
  install-rust-macos.sh install --version X.Y.Z
  install-rust-macos.sh update  --version X.Y.Z
  install-rust-macos.sh install --version X.Y.Z --archive FILE --checksum FILE
  install-rust-macos.sh update  --version X.Y.Z --archive FILE --checksum FILE
  install-rust-macos.sh rollback [--version X.Y.Z]
  install-rust-macos.sh uninstall
  install-rust-macos.sh --help

Installs an Apple Silicon release in ~/Library/Application Support/Agenturm/Rust
and selects it through ~/.local/bin/agenturm-rust. macOS 13 Ventura or newer is
required on Apple Silicon (arm64); Intel and Rosetta are unsupported.

Install/update download the exact archive and SHA-256 sidecar from GitHub Releases
(https://github.com/abhishekash/agenturm/releases/download/rust-v<VERSION>/agenturm-VERSION-macos-aarch64.tar.gz)
unless local --archive and --checksum files are supplied. The final archive is
validated for its SHA-256 checksum, closed bundle layout, adapters, metadata,
arm64 binaries and exact --version before replacing any installed files.
Repeated installs of an installed version are safe. --rollback selects the
previously recorded release (or an installed version passed with --version).

No sudo, Apple ID, Developer ID signature, certificate, notarization, or paid
credentials are required or used. Uninstall removes managed program files and
retains history, configuration and unrelated files.
HELP
}

action=${1:-}
[[ $# -gt 0 ]] || { usage >&2; exit 2; }
shift
case "$action" in
  install|update|rollback|uninstall) ;;
  -h|--help|help) usage; exit 0;;
  *) usage >&2; exit 2;;
esac

version=
archive_input=
checksum_input=
while (($#)); do
  case "$1" in
    --version) (($# >= 2)) || fail '--version needs a value'; version=$2; shift 2;;
    --archive) (($# >= 2)) || fail '--archive needs a value'; archive_input=$2; shift 2;;
    --checksum) (($# >= 2)) || fail '--checksum needs a value'; checksum_input=$2; shift 2;;
    -h|--help) usage; exit 0;;
    *) fail "unknown option: $1";;
  esac
done

if [[ $action == uninstall ]]; then
  [[ -z $version$archive_input$checksum_input ]] || fail 'uninstall does not accept release options'
elif [[ $action == rollback ]]; then
  [[ -z $archive_input && -z $checksum_input ]] || fail 'rollback does not accept --archive or --checksum'
  if [[ -n $version ]]; then
    [[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail '--version requires an exact X.Y.Z release'
  fi
else
  [[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail '--version requires an exact X.Y.Z release'
  [[ -z $archive_input && -z $checksum_input || -n $archive_input && -n $checksum_input ]] ||
    fail '--archive and --checksum must be supplied together'
fi

[[ $(uname -s) == Darwin && $(uname -m) == arm64 ]] ||
  fail 'Apple Silicon macOS is required; Intel Macs and Rosetta are unsupported'
command -v sw_vers >/dev/null 2>&1 || fail 'sw_vers is required'
macos_version=$(sw_vers -productVersion) || fail 'could not determine macOS version'
macos_major=${macos_version%%.*}
[[ $macos_major =~ ^[0-9]+$ ]] || fail 'could not determine macOS version'
(( macos_major >= 13 )) || fail 'macOS 13 Ventura or newer is required'

for tool in awk sed grep find sort cmp diff wc tr tar mktemp readlink; do
  command -v "$tool" >/dev/null 2>&1 || fail "$tool is required"
done
if command -v shasum >/dev/null 2>&1; then
  checksum() { shasum -a 256 "$1" | awk '{print $1}'; }
else
  command -v sha256sum >/dev/null 2>&1 || fail 'shasum or sha256sum is required'
  checksum() { sha256sum "$1" | awk '{print $1}'; }
fi

home=${HOME:?HOME is required}
[[ $home == /* && $home != *[[:cntrl:]]* ]] || fail 'HOME must be an absolute path'
root="$home/Library/Application Support/Agenturm/Rust"
releases="$root/releases"
marker="$root/.managed-by-agenturm-rust-macos"
state="$root/.installer-state"
app_support="$home/Library/Application Support/Agenturm"
bin_dir="$home/.local/bin"
launcher="$bin_dir/agenturm-rust"
state_header=agenturm-rust-macos-state-v1
marker_text=agenturm-rust-macos-v1
release_name_re='^agenturm-[0-9]+\.[0-9]+\.[0-9]+-macos-aarch64$'
binaries='agenturm agenturm-plugin-host agenturm-codex-harness agenturm-pi-harness agenturm-claude-harness agenturm-kiro-harness agenturm-opencode-harness'
resources='LICENSE INSTALL.md install-rust-macos.sh agenturm-plugins.json release-metadata.json'
adapters='codex pi claude kiro opencode'

work=
download_dir=
link_stage=
new_release=
created_marker=no
state_old=
state_existed=no
state_changed=no
committed=no
new_target=
root_created=no
releases_created=no
lock_dir=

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
    if [[ $state_changed == yes ]]; then
      if [[ $state_existed == yes && -n $state_old && -f $state_old ]]; then
        mv -f "$state_old" "$state" 2>/dev/null || cp -p "$state_old" "$state" 2>/dev/null || true
      elif [[ $state_existed == no ]]; then
        rm -f "$state" 2>/dev/null || true
      fi
    fi
    if [[ $created_marker == yes ]]; then
      rm -f "$marker" 2>/dev/null || true
    fi
  fi
  if [[ -n $link_stage && -d $link_stage && ! -L $link_stage ]]; then
    rm -rf "$link_stage" 2>/dev/null || true
  fi
  if [[ -n $work && -d $work && ! -L $work ]]; then
    rm -rf "$work" 2>/dev/null || true
  fi
  if [[ -n $download_dir && -d $download_dir && ! -L $download_dir ]]; then
    rm -rf "$download_dir" 2>/dev/null || true
  fi
  if [[ -n $lock_dir && -d $lock_dir && ! -L $lock_dir ]]; then
    rmdir "$lock_dir" 2>/dev/null || true
  fi
  if [[ $committed != yes ]]; then
    if [[ $releases_created == yes && -n $root && -d $root/releases && ! -L $root/releases ]]; then
      rmdir "$root/releases" 2>/dev/null || true
    fi
    if [[ $root_created == yes && -n $root && -d $root && ! -L $root ]]; then
      rmdir "$root" 2>/dev/null || true
    fi
  fi
  return "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

print_path_guidance() {
  case ":$PATH:" in
    *":$bin_dir:"*) printf 'Run: agenturm-rust\n' ;;
    *) printf 'Add to PATH if needed: export PATH="%s:$PATH"; open a new terminal, then run agenturm-rust.\n' "$bin_dir" ;;
  esac
}

print_gatekeeper_note() {
  printf 'This direct-download build has no Apple Developer ID signature or notarization. If macOS blocks first launch, approve only Agenturm in Privacy & Security; keep Gatekeeper enabled.\n'
}

ensure_parent_dirs() {
  mkdir -p "$app_support" "$bin_dir" || fail 'could not create installation parent directories'
  [[ -d $app_support && ! -L $app_support && -d $bin_dir && ! -L $bin_dir ]] || fail 'installation parents must be real directories'
  [[ $(stat -f %u "$app_support") == $(id -u) && $(stat -f %u "$bin_dir") == $(id -u) ]] ||
    fail 'installation parents must be owned by the current user'
}

validate_managed_marker() {
  [[ -f $marker && ! -L $marker && -O $marker && $(cat "$marker") == "$marker_text" ]] ||
    fail 'invalid installer ownership marker'
}

validate_preflight() {
  [[ ! -L $root && (! -e $root || -d $root) ]] || fail 'managed install root must be a real directory'
  if [[ -e $root ]]; then
    [[ $(stat -f %u "$root") == $(id -u) ]] || fail 'managed install root must be owned by the current user'
  fi
  if [[ -e $marker || -L $marker ]]; then
    validate_managed_marker
  else
    [[ ! -e $releases && ! -L $releases ]] || fail 'refusing to overwrite an unrecognized releases directory'
  fi
  [[ ! -L $releases ]] || fail 'managed releases path must not be a symlink'
  if [[ -e $releases ]]; then
    [[ -d $releases && $(stat -f %u "$releases") == $(id -u) ]] || fail 'managed releases directory must be owned by the current user'
  fi
  if [[ -L $launcher ]]; then
    local target relative candidate
    target=$(readlink "$launcher")
    case "$target" in
      "$releases/"*/bin/agenturm)
        relative=${target#"$releases/"}
        candidate=${relative%/bin/agenturm}
        [[ $candidate =~ $release_name_re ]] || fail 'launcher points outside this managed installation'
        ;;
      *) fail 'launcher points outside this managed installation';;
    esac
  elif [[ -e $launcher ]]; then
    fail 'launcher exists and is not a symlink'
  fi
}

validate_state_file() {
  local lines header current_line previous_line current_value previous_value
  [[ -f $state && ! -L $state && -O $state && $(stat -f %u "$state") == $(id -u) ]] ||
    fail 'installer state file is invalid'
  lines=$(wc -l < "$state" | tr -d '[:space:]')
  [[ $lines == 3 ]] || fail 'installer state file is invalid'
  header=$(sed -n '1p' "$state")
  current_line=$(sed -n '2p' "$state")
  previous_line=$(sed -n '3p' "$state")
  [[ $header == "$state_header" ]] || fail 'installer state file is invalid'
  case "$current_line" in 'current '*) current_value=${current_line#current };; *) fail 'installer state file is invalid';; esac
  case "$previous_line" in 'previous '*) previous_value=${previous_line#previous };; *) fail 'installer state file is invalid';; esac
  [[ $current_value =~ $release_name_re ]] || fail 'installer state file is invalid'
  if [[ $previous_value != none ]]; then
    [[ $previous_value =~ $release_name_re ]] || fail 'installer state file is invalid'
  fi
  state_current=$current_value
  state_previous=$previous_value
}

selected_release_from_launcher() {
  [[ -L $launcher ]] || return 0
  local target relative candidate
  target=$(readlink "$launcher")
  case "$target" in
    "$releases/"*/bin/agenturm)
      relative=${target#"$releases/"}
      candidate=${relative%/bin/agenturm}
      [[ $candidate =~ $release_name_re ]] || fail 'launcher points outside this managed installation'
      printf '%s\n' "$candidate"
      ;;
    *) fail 'launcher points outside this managed installation';;
  esac
}

validate_bundle_contents() {
  local bundle=$1 expected_version=$2 verify_arch=$3
  local binary executable resource adapter digest_actual reported metadata catalog
  [[ -d $bundle && ! -L $bundle ]] || fail 'bundle directory is missing'
  [[ -z $(find "$bundle" -type l -print) ]] || fail 'bundle contains symbolic links'
  for binary in $binaries; do
    executable="$bundle/bin/$binary"
    [[ -f $executable && ! -L $executable && -x $executable ]] || fail "bundle is missing executable $binary"
  done
  for resource in $resources; do
    [[ -f $bundle/$resource && ! -L $bundle/$resource ]] || fail "bundle is missing file $resource"
  done
  metadata="$bundle/release-metadata.json"
  grep -Eq '"target"[[:space:]]*:[[:space:]]*"aarch64-apple-darwin"' "$metadata" || fail 'archive target metadata is not Apple Silicon macOS'
  grep -Eq '"architectures"[[:space:]]*:[[:space:]]*\[[[:space:]]*"arm64"[[:space:]]*\]' "$metadata" || fail 'archive architecture metadata is not arm64'
  grep -Eq '"minimum_macos"[[:space:]]*:[[:space:]]*"13\.0"' "$metadata" || fail 'unsupported minimum macOS metadata'
  catalog="$bundle/agenturm-plugins.json"
  sed 's/[[:space:]]//g' "$catalog" > "$work/catalog.compact"
  [[ $(grep -o '"plugin_id"' "$work/catalog.compact" | wc -l | tr -d '[:space:]') == 5 ]] ||
    fail 'archive plugin catalog does not contain five adapters'
  for adapter in $adapters; do
    executable="$bundle/bin/agenturm-$adapter-harness"
    digest_actual=$(checksum "$executable")
    grep -Eq "\"plugin_id\":\"example\\.rust-$adapter-harness\"" "$work/catalog.compact" ||
      fail "archive plugin catalog is missing $adapter adapter"
    grep -F "\"adapter\":\"bin/agenturm-$adapter-harness\"" "$work/catalog.compact" | grep -Fq "\"sha256\":\"$digest_actual\"" ||
      fail "archive adapter digest mismatch: $adapter"
  done
  if [[ $verify_arch == yes ]]; then
    for binary in $binaries; do
      executable="$bundle/bin/$binary"
      [[ $(lipo -archs "$executable") == arm64 ]] || fail "bundle contains a non-Apple-Silicon executable: $binary"
      vtool -show-build "$executable" | grep -q 'minos 13.0' || fail "binary does not declare the macOS 13 minimum: $binary"
    done
  fi
  reported=$("$bundle/bin/agenturm" --version 2>/dev/null) || fail 'archive binary cannot run on this system'
  [[ $reported == "agenturm $expected_version" ]] || fail 'archive version does not match --version'
}

validate_checksum_sidecar() {
  local file=$1 archive_name=$2 line digest
  [[ -f $file && ! -L $file ]] || fail 'checksum sidecar must be a regular file'
  [[ $(wc -c < "$file" | tr -d '[:space:]') -le 256 ]] || fail 'SHA-256 sidecar exceeds its size limit'
  [[ $(wc -l < "$file" | tr -d '[:space:]') == 1 ]] || fail 'SHA-256 sidecar must contain exactly one line'
  IFS= read -r line < "$file" || fail 'SHA-256 sidecar is empty or unreadable'
  [[ $line =~ ^[0-9a-f]{64} ]] || fail 'invalid SHA-256 sidecar'
  digest=${line%% *}
  [[ $digest =~ ^[0-9a-f]{64}$ ]] || fail 'invalid SHA-256 sidecar'
  [[ $line == "$digest  $archive_name" ]] || fail 'checksum sidecar does not name the requested archive'
}

validate_archive_inventory() {
  local archive=$1 name=$2 expected members
  [[ $(wc -c < "$archive" | tr -d '[:space:]') -le 104857600 ]] || fail 'archive exceeds the 100 MiB limit'
  expected="$work/expected"
  {
    printf '%s/\n%s/bin/\n' "$name" "$name"
    for resource in $resources; do printf '%s/%s\n' "$name" "$resource"; done
    for binary in $binaries; do printf '%s/bin/%s\n' "$name" "$binary"; done
  } | LC_ALL=C sort > "$expected"
  if ! tar -tzf "$archive" | LC_ALL=C sort > "$work/members"; then
    fail 'archive is not a valid tar.gz bundle'
  fi
  cmp -s "$expected" "$work/members" || fail 'archive is missing required bundle members or contains unexpected files'
  if ! tar -tvzf "$archive" | awk 'substr($0,1,1) != "-" && substr($0,1,1) != "d" { bad=1 } END { exit bad }'; then
    fail 'archive contains links or special files'
  fi
}

commit_selection() {
  local new_current=$1 new_previous=$2 target_binary=$3
  state_old="$work/state.previous"
  state_existed=no
  if [[ -e $state || -L $state ]]; then
    state_existed=yes
    cp -p "$state" "$state_old" || fail 'could not preserve installer state'
  fi
  printf '%s\ncurrent %s\nprevious %s\n' "$state_header" "$new_current" "$new_previous" > "$work/state.next"
  chmod 600 "$work/state.next"
  link_stage=$(mktemp -d "$bin_dir/.agenturm-rust-link.XXXXXXXX") || fail 'could not create launcher staging directory'
  ln -s "$target_binary" "$link_stage/launcher" || fail 'could not stage launcher symlink'
  state_changed=yes
  mv -f "$work/state.next" "$state" || fail 'could not update installer state'
  new_target=$target_binary
  mv -f "$link_stage/launcher" "$launcher" || fail 'could not atomically select the release'
  committed=yes
}

acquire_root_and_work() {
  if [[ ! -e $root ]]; then
    mkdir -p "$root" || fail 'could not create managed install root'
    chmod 700 "$root" || fail 'could not secure managed install root'
    root_created=yes
  fi
  [[ -d $root && ! -L $root && $(stat -f %u "$root") == $(id -u) && -w $root ]] ||
    fail 'managed install root must be owned by the current user and writable'
  mkdir "$root/.install-lock" 2>/dev/null ||
    fail "another installer is active; if it was interrupted, remove $root/.install-lock after checking"
  lock_dir="$root/.install-lock"
  work=$(mktemp -d "$root/.install.XXXXXXXX") || fail 'could not create staging directory'
}

remove_managed_release() {
  local dir=$1 file resource binary
  [[ -d $dir && ! -L $dir && $(stat -f %u "$dir") == $(id -u) ]] ||
    fail "refusing to remove altered managed release: $dir"
  if [[ -e $dir/bin || -L $dir/bin ]]; then
    [[ -d $dir/bin && ! -L $dir/bin && $(stat -f %u "$dir/bin") == $(id -u) ]] ||
      fail "refusing to remove altered managed release: $dir"
    for binary in $binaries; do
      file="$dir/bin/$binary"
      if [[ -e $file || -L $file ]]; then
        [[ -f $file && ! -L $file && -O $file ]] || fail "refusing to remove altered managed file: $file"
        rm -f "$file"
      fi
    done
    rmdir "$dir/bin" 2>/dev/null || printf 'Retained unrelated files in %s\n' "$dir/bin"
  fi
  for resource in $resources; do
    file="$dir/$resource"
    if [[ -e $file || -L $file ]]; then
      [[ -f $file && ! -L $file && -O $file ]] || fail "refusing to remove altered managed file: $file"
      rm -f "$file"
    fi
  done
  rmdir "$dir" 2>/dev/null || printf 'Retained unrelated files in %s\n' "$dir"
}

if [[ $action == uninstall ]]; then
  if [[ ! -e $root ]]; then
    exit 0
  fi
  [[ -d $root && ! -L $root && -O $root ]] || fail "refusing to remove unrecognized path: $root"
  [[ ! -L $releases ]] || fail 'managed releases path must not be a symlink'
  validate_managed_marker
  mkdir "$root/.install-lock" 2>/dev/null ||
    fail "another installer is active; if it was interrupted, remove $root/.install-lock after checking"
  lock_dir="$root/.install-lock"
  if [[ -L $launcher ]]; then
    target=$(readlink "$launcher")
    case "$target" in
      "$releases/"*/bin/agenturm)
        relative=${target#"$releases/"}
        candidate=${relative%/bin/agenturm}
        [[ $candidate =~ $release_name_re ]] || fail 'launcher points outside the managed installation'
        ;;
      *) fail 'launcher points outside the managed installation';;
    esac
    rm -f "$launcher"
  elif [[ -e $launcher ]]; then
    fail 'launcher exists and is not a managed symlink'
  fi
  if [[ -d $releases ]]; then
    for entry in "$releases"/*; do
      [[ -e $entry || -L $entry ]] || continue
      entry_name=${entry##*/}
      if [[ $entry_name =~ $release_name_re ]]; then
        remove_managed_release "$entry"
      fi
    done
    rmdir "$releases" 2>/dev/null || true
  fi
  if [[ -e $state || -L $state ]]; then
    [[ -f $state && ! -L $state && -O $state ]] || fail 'refusing to remove altered installer state'
    rm -f "$state"
  fi
  rm -f "$marker"
  printf 'Removed the managed Agenturm Rust launcher and program files. History and configuration were retained.\n'
  exit 0
fi

ensure_parent_dirs

if [[ $action == rollback ]]; then
  [[ -d $root && ! -L $root && -O $root ]] || fail "no managed installation at $root"
  validate_preflight
  validate_managed_marker
  [[ -L $launcher ]] || fail 'no managed launcher is selected'
  selected_before=$(selected_release_from_launcher)
  [[ -n $selected_before ]] || fail 'no managed launcher is selected'
  acquire_root_and_work
  target_name=
  if [[ -n $version ]]; then
    target_name="agenturm-$version-macos-aarch64"
  else
    [[ -e $state || -L $state ]] || fail 'no previous release is recorded; use --version X.Y.Z'
    validate_state_file
    [[ $state_previous != none ]] || fail 'no previous release is available to roll back'
    target_name=$state_previous
  fi
  if [[ -e $state || -L $state ]]; then
    validate_state_file
  fi
  [[ $target_name =~ $release_name_re ]] || fail 'invalid rollback target release'
  [[ $target_name != "$selected_before" ]] || {
    printf 'Agenturm Rust %s is already selected at %s\n' "${target_name#agenturm-}" "$launcher"
    print_path_guidance
    exit 0
  }
  target_version=${target_name#agenturm-}
  target_version=${target_version%-macos-aarch64}
  target_dir="$releases/$target_name"
  validate_bundle_contents "$target_dir" "$target_version" no
  commit_selection "$target_name" "$selected_before" "$target_dir/bin/agenturm"
  printf 'Rolled back Agenturm Rust to %s at %s\n' "$target_version" "$launcher"
  print_path_guidance
  exit 0
fi

# install/update
for tool in curl lipo vtool; do
  command -v "$tool" >/dev/null 2>&1 || fail "$tool is required"
done
validate_preflight

archive_name="agenturm-$version-macos-aarch64.tar.gz"
name="agenturm-$version-macos-aarch64"
if [[ -n $archive_input ]]; then
  archive_input=${archive_input%/}
  checksum_input=${checksum_input%/}
  archive=$archive_input
  checksum=$checksum_input
  [[ ${archive##*/} == "$archive_name" ]] || fail 'archive name does not match the requested version/target'
  [[ -f $archive && ! -L $archive ]] || fail 'archive must be a regular file'
  [[ -f $checksum && ! -L $checksum ]] || fail 'checksum sidecar must be a regular file'
else
  download_dir=$(mktemp -d "${TMPDIR:-/tmp}/agenturm-macos-download.XXXXXXXX") || fail 'could not create download directory'
  release_url="https://github.com/abhishekash/agenturm/releases/download/rust-v$version"
  if ! curl -q --fail --location --silent --show-error --retry 3 --proto '=https' --proto-redir '=https' \
    --tlsv1.2 --connect-timeout 15 --max-time 300 --max-filesize 104857600 \
    "$release_url/$archive_name" -o "$download_dir/$archive_name"; then
    fail "could not download $archive_name"
  fi
  if ! curl -q --fail --location --silent --show-error --retry 3 --proto '=https' --proto-redir '=https' \
    --tlsv1.2 --connect-timeout 15 --max-time 60 --max-filesize 256 \
    "$release_url/$archive_name.sha256" -o "$download_dir/$archive_name.sha256"; then
    fail 'could not download the SHA-256 sidecar'
  fi
  archive="$download_dir/$archive_name"
  checksum="$download_dir/$archive_name.sha256"
fi
validate_checksum_sidecar "$checksum" "$archive_name"
expected_digest=$(sed -n '1p' "$checksum" | awk '{print $1}')
actual_digest=$(checksum "$archive")
[[ $actual_digest == "$expected_digest" ]] || fail 'archive checksum mismatch'

acquire_root_and_work
validate_archive_inventory "$archive" "$name"
stage="$work/extract"
mkdir "$stage"
if ! tar -xzf "$archive" -C "$stage" -- "$name"; then
  fail 'could not extract the archive bundle'
fi
bundle="$stage/$name"
[[ -d $bundle && ! -L $bundle ]] || fail 'archive is missing the bundle directory'
validate_bundle_contents "$bundle" "$version" yes

selected_before=$(selected_release_from_launcher)
if [[ -e $releases || -L $releases ]]; then
  [[ -d $releases && ! -L $releases && $(stat -f %u "$releases") == $(id -u) && -w $releases ]] ||
    fail 'managed releases directory must be owned by the current user and writable'
else
  mkdir "$releases" || fail 'could not create releases directory'
  chmod 700 "$releases"
  releases_created=yes
fi

release="$releases/$name"
if [[ -e $release || -L $release ]]; then
  [[ -d $release && ! -L $release && $(stat -f %u "$release") == $(id -u) ]] ||
    fail 'existing release directory is not owned by you'
  [[ -d $release/bin && ! -L $release/bin && $(stat -f %u "$release/bin") == $(id -u) ]] ||
    fail 'existing release bin directory is not owned by you'
  [[ -z $(find "$release" -type l -print) ]] || fail 'existing release contains a symbolic link; remove it and retry'
  diff -qr "$bundle" "$release" >/dev/null 2>&1 ||
    fail "version is already installed with different files; refusing to replace it"
  for binary in $binaries; do
    installed="$release/bin/$binary"
    [[ -f $installed && ! -L $installed && -x $installed ]] ||
      fail "existing release executable is not a regular executable file: $binary"
  done
else
  new_release="$release"
  mv "$bundle" "$release"
fi

state_existed=no
if [[ -e $state || -L $state ]]; then
  validate_state_file
  state_existed=yes
fi
if [[ $selected_before == "$name" ]]; then
  if [[ ! -e $marker && ! -L $marker ]]; then
    created_marker=yes
    printf '%s\n' "$marker_text" > "$work/marker.next"
    chmod 600 "$work/marker.next"
    mv -f "$work/marker.next" "$marker" || fail 'could not write installer ownership marker'
  fi
  committed=yes
  printf 'Agenturm Rust %s is already installed and selected at %s\n' "$version" "$launcher"
  print_path_guidance
  exit 0
fi

previous=none
if [[ -n $selected_before ]]; then
  previous=$selected_before
fi
if [[ ! -e $marker && ! -L $marker ]]; then
  printf '%s\n' "$marker_text" > "$work/marker.next"
  chmod 600 "$work/marker.next"
  mv -f "$work/marker.next" "$marker" || fail 'could not write installer ownership marker'
  created_marker=yes
fi
commit_selection "$name" "$previous" "$release/bin/agenturm"
printf 'Installed Agenturm Rust %s at %s\n' "$version" "$launcher"
print_path_guidance
print_gatekeeper_note
