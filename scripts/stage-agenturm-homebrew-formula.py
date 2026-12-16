#!/usr/bin/env python3
"""Stage abhishekash/homebrew-tap Formula/agenturm.rb from a published release.

The script never downloads, commits or pushes. The release workflow downloads
the exact public GitHub Release assets into --release-dir and records the
release asset metadata in --release-assets before running this checker.

Before touching the local tap checkout it verifies the exact release URLs and
digests, the strict one-line sidecars, every archive's closed bundle layout,
plugin catalog digests, version/target names and macOS release metadata. It
updates the formula only when the new version is newer; an identical rerun is a
no-op and a same-version or downgrade mismatch fails without changing the tap.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import stat
import sys
import tarfile
import tempfile
from pathlib import Path

RELEASE_REPOSITORY = "abhishekash/agenturm"
RELEASE_URL_ROOT = f"https://github.com/{RELEASE_REPOSITORY}/releases/download"
TARGETS = ("macos-aarch64", "linux-x86_64", "linux-aarch64")
ADAPTERS = ("codex", "pi", "claude", "kiro", "opencode")
BASE_BINARIES = ("agenturm", "agenturm-plugin-host")
LINUX_EXTRA_BINARIES = ("agenturm-connector", "agenturm-storage-service")
MAX_ARCHIVE_BYTES = 104_857_600
MAX_SIDECAR_BYTES = 256
VERSION_RE = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+$")
SIDECAR_LINE_RE = re.compile(r"^([0-9a-f]{64})  ([^/\n]+\.tar\.gz)$")
EXISTING_VERSION_RE = re.compile(r'^  version "([0-9]+\.[0-9]+\.[0-9]+)"$', re.MULTILINE)
UNSUPPORTED_MACOS = sorted(
    [
        "x86_64-apple-darwin",
        "Rosetta",
        "systemd",
        "managed-background-service",
        "Linux-only-process-inspection",
        "workspace-backup-restore",
        "private-content-capture",
    ]
)

FORMULA_TEMPLATE = """class Agenturm < Formula
  desc "Terminal cockpit for AI coding agent sessions"
  homepage "https://www.agenturm.dev"
  url "https://github.com/abhishekash/agenturm/releases/download/rust-v__VERSION__/agenturm-__VERSION__-linux-x86_64.tar.gz"
  version "__VERSION__"
  sha256 "__SHA_LINUX_X86_64__"
  license "MIT"

  on_macos do
    depends_on arch: :arm64
    depends_on macos: :ventura

    on_arm do
      url "https://github.com/abhishekash/agenturm/releases/download/rust-v__VERSION__/agenturm-__VERSION__-macos-aarch64.tar.gz"
      sha256 "__SHA_MACOS_AARCH64__"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/abhishekash/agenturm/releases/download/rust-v__VERSION__/agenturm-__VERSION__-linux-aarch64.tar.gz"
      sha256 "__SHA_LINUX_AARCH64__"
    end
  end

  def install
    bundle = Dir["agenturm-__VERSION__-*"]
    if bundle.length == 1
      libexec.install bundle.first => "agenturm"
      app = libexec/"agenturm"
    else
      odie "Expected at most one Agenturm bundle root" if bundle.length > 1
      odie "Missing Agenturm plugin catalog" unless File.file?("agenturm-plugins.json")
      odie "Missing Agenturm binary directory" unless File.directory?("bin")

      libexec.install Dir["*"]
      app = libexec
    end
    bin.install_symlink app/"bin/agenturm" => "agenturm"
  end

  test do
    require "json"

    assert_match "agenturm __VERSION__", shell_output("#{bin}/agenturm --version")

    home = testpath/"home"
    codex = home/".codex/sessions/2026/11/20"
    pi = home/".pi/agent/sessions/project"
    codex.mkpath
    pi.mkpath
    (codex/"session.jsonl").write(<<~JSONL)
      {"type":"session_meta","payload":{"id":"brew-codex"}}
      {"type":"event_msg","timestamp":"2026-11-20T12:00:00Z","payload":{"type":"task_started","turn_id":"turn-1"}}
      {"type":"token_usage_record","timestamp":"2026-11-20T12:00:02Z","payload":{"type":"token_usage_record","turn_id":"turn-1","response_id":"response-1","usage":{"input_tokens":7,"output_tokens":3,"total_tokens":10}}}
    JSONL
    (pi/"session.jsonl").write(<<~JSONL)
      {"type":"session","id":"brew-pi"}
      {"type":"message","id":"assistant-1","timestamp":"2026-11-20T12:00:01Z","message":{"role":"assistant","stopReason":"stop","usage":{"input":8,"output":3},"content":[]}}
    JSONL

    ENV["HOME"] = home.to_s
    config = shell_output("#{bin}/agenturm discover --sessions-per-harness 1")
    config_path = testpath/"sources.json"
    config_path.write(config)
    database = testpath/"history.sqlite"
    system bin/"agenturm", "collect", "--config", config_path, "--db", database
    rows = JSON.parse(shell_output("#{bin}/agenturm query --db #{database}"))["observations"]
    usage = rows.filter_map do |row|
      if row.dig("observation", "kind") != "usage"
        next
      end

      [row.dig("identity", "session_id"), row.dig("observation", "input_tokens"),
       row.dig("observation", "output_tokens")]
    end
    assert_equal [["brew-codex", 7, 3], ["brew-pi", 8, 3]], usage.sort
  end
end
"""


class VerificationError(Exception):
    pass


def require(condition: bool, message: str) -> None:
    if not condition:
        raise VerificationError(message)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def require_regular_file(path: Path, label: str) -> None:
    try:
        info = path.lstat()
    except FileNotFoundError:
        raise VerificationError(f"missing {label}: {path}") from None
    require(not stat.S_ISLNK(info.st_mode), f"{label} must not be a symbolic link: {path}")
    require(stat.S_ISREG(info.st_mode), f"{label} must be a regular file: {path}")


def read_regular_file(path: Path, label: str) -> bytes:
    require_regular_file(path, label)
    return path.read_bytes()


def load_release_assets(path: Path) -> dict[str, dict]:
    data = json.loads(read_regular_file(path, "release asset metadata").decode("utf-8"))
    require(isinstance(data, dict), "release asset metadata must be a JSON object")
    assets = data.get("assets")
    require(isinstance(assets, list), "release asset metadata must contain an assets list")
    by_name: dict[str, dict] = {}
    for entry in assets:
        require(isinstance(entry, dict), "release asset entry must be a JSON object")
        name = entry.get("name")
        require(isinstance(name, str) and name, "release asset entry is missing a name")
        require(name not in by_name, f"duplicate release asset metadata entry: {name}")
        by_name[name] = entry
    return by_name


def verify_sidecar(sidecar_path: Path, archive_name: str, archive_digest: str) -> None:
    data = read_regular_file(sidecar_path, "checksum sidecar")
    require(len(data) <= MAX_SIDECAR_BYTES, f"checksum sidecar exceeds its size limit: {sidecar_path.name}")
    try:
        text = data.decode("ascii")
    except UnicodeDecodeError:
        raise VerificationError(f"checksum sidecar is not ASCII: {sidecar_path.name}") from None
    require(text.endswith("\n") and text.count("\n") == 1, f"checksum sidecar must contain one newline-terminated line: {sidecar_path.name}")
    match = SIDECAR_LINE_RE.fullmatch(text[:-1])
    require(match is not None, f"invalid checksum sidecar syntax: {sidecar_path.name}")
    digest, filename = match.groups()
    require(filename == archive_name, f"checksum sidecar names {filename}, expected {archive_name}")
    require(digest == archive_digest, f"checksum sidecar digest mismatch: {archive_name}")


def parsed_json_member(files: dict[str, bytes], member: str, label: str):
    try:
        return json.loads(files[member].decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise VerificationError(f"invalid {label}: {exc}") from None


def validate_bundle(version: str, target: str, archive_path: Path) -> None:
    root = f"agenturm-{version}-{target}"
    is_macos = target == "macos-aarch64"
    binaries = list(BASE_BINARIES) + ([] if is_macos else list(LINUX_EXTRA_BINARIES))
    binaries += [f"agenturm-{adapter}-harness" for adapter in ADAPTERS]
    resources = ["LICENSE", "INSTALL.md", "agenturm-plugins.json"]
    if is_macos:
        resources += ["install-rust-macos.sh", "release-metadata.json"]
    expected_dirs = {root, f"{root}/bin"}
    expected_files = {f"{root}/{name}" for name in resources}
    expected_files.update(f"{root}/bin/{name}" for name in binaries)
    expected = expected_dirs | expected_files

    require(archive_path.stat().st_size <= MAX_ARCHIVE_BYTES, f"archive exceeds the 100 MiB limit: {archive_path.name}")
    files: dict[str, bytes] = {}
    members: set[str] = set()
    try:
        with tarfile.open(archive_path, "r:gz") as archive:
            for member in archive:
                name = member.name.rstrip("/")
                require(name in expected, f"archive contains an unexpected member: {name} in {archive_path.name}")
                require(name not in members, f"archive contains a duplicate member: {name} in {archive_path.name}")
                members.add(name)
                if name in expected_dirs:
                    require(member.isdir(), f"archive directory member is not a directory: {name}")
                    continue
                require(member.isreg(), f"archive contains a link or special file: {name} in {archive_path.name}")
                extracted = archive.extractfile(member)
                require(extracted is not None, f"archive member cannot be read: {name}")
                data = extracted.read()
                files[name] = data
                if name.startswith(f"{root}/bin/") or name == f"{root}/install-rust-macos.sh":
                    require(bool(member.mode & 0o111), f"archive executable is not marked executable: {name}")
    except (tarfile.TarError, OSError) as exc:
        raise VerificationError(f"archive is not a valid tar.gz bundle: {archive_path.name}: {exc}") from None

    require(members == expected, f"archive does not match the closed bundle inventory: {archive_path.name}")

    catalog = parsed_json_member(files, f"{root}/agenturm-plugins.json", "plugin catalog")
    require(isinstance(catalog, dict) and catalog.get("version") == 1, f"invalid plugin catalog version in {archive_path.name}")
    plugins = catalog.get("plugins")
    require(isinstance(plugins, list) and len(plugins) == 5, f"plugin catalog must contain five adapters in {archive_path.name}")
    expected_ids = {f"example.rust-{adapter}-harness" for adapter in ADAPTERS}
    actual_ids = set()
    for plugin in plugins:
        require(isinstance(plugin, dict), f"plugin catalog entry must be an object in {archive_path.name}")
        plugin_id = plugin.get("plugin_id")
        require(isinstance(plugin_id, str), f"plugin catalog entry is missing a plugin_id in {archive_path.name}")
        actual_ids.add(plugin_id)
    require(actual_ids == expected_ids, f"plugin catalog IDs do not match the bundled adapters in {archive_path.name}")
    for adapter in ADAPTERS:
        plugin_id = f"example.rust-{adapter}-harness"
        adapter_path = f"bin/agenturm-{adapter}-harness"
        matches = [plugin for plugin in plugins if plugin.get("plugin_id") == plugin_id]
        require(len(matches) == 1, f"plugin catalog is missing or duplicates {plugin_id} in {archive_path.name}")
        plugin = matches[0]
        require(plugin.get("adapter") == adapter_path, f"plugin adapter path mismatch for {plugin_id} in {archive_path.name}")
        require(plugin.get("protocol") == 1, f"plugin protocol mismatch for {plugin_id} in {archive_path.name}")
        require(plugin.get("features") == ["source-adapter/1", "configured-root/1"], f"plugin features mismatch for {plugin_id} in {archive_path.name}")
        require(plugin.get("observation_format") == "agenturm-observations/1", f"plugin observation format mismatch for {plugin_id} in {archive_path.name}")
        discovery = plugin.get("discovery")
        require(isinstance(discovery, dict) and discovery.get("namespace") == adapter, f"plugin discovery namespace mismatch for {plugin_id} in {archive_path.name}")
        actual = sha256_bytes(files[f"{root}/{adapter_path}"])
        require(plugin.get("sha256") == actual, f"plugin adapter digest mismatch for {plugin_id} in {archive_path.name}")

    if is_macos:
        metadata = parsed_json_member(files, f"{root}/release-metadata.json", "release metadata")
        expected_metadata = {
            "schema_version": 1,
            "target": "aarch64-apple-darwin",
            "architectures": ["arm64"],
            "minimum_macos": "13.0",
            "distribution": "direct-github-release",
            "signature": "unsigned",
            "notarization": "none",
            "integrity": "HTTPS download plus SHA-256 sidecar",
            "collection_mode": "foreground-cockpit",
        }
        require(isinstance(metadata, dict), f"release metadata must be a JSON object in {archive_path.name}")
        for key, value in expected_metadata.items():
            require(metadata.get(key) == value, f"release metadata {key} mismatch in {archive_path.name}")
        unsupported = metadata.get("unsupported")
        require(isinstance(unsupported, list) and sorted(unsupported) == UNSUPPORTED_MACOS, f"release metadata unsupported list mismatch in {archive_path.name}")


def verify_release(version: str, release_dir: Path, release_assets: Path) -> dict[str, str]:
    require(VERSION_RE.fullmatch(version) is not None, f"invalid release version: {version}")
    require(release_dir.is_dir() and not release_dir.is_symlink(), f"release directory is missing or is a symbolic link: {release_dir}")
    metadata = load_release_assets(release_assets)
    digests: dict[str, str] = {}

    for target in TARGETS:
        archive_name = f"agenturm-{version}-{target}.tar.gz"
        sidecar_name = f"{archive_name}.sha256"
        expected_url = f"{RELEASE_URL_ROOT}/rust-v{version}/{archive_name}"
        sidecar_url = f"{RELEASE_URL_ROOT}/rust-v{version}/{sidecar_name}"

        archive_path = release_dir / archive_name
        sidecar_path = release_dir / sidecar_name
        require_regular_file(archive_path, "release archive")
        require_regular_file(sidecar_path, "checksum sidecar")
        archive_digest = sha256_file(archive_path)
        sidecar_digest = sha256_file(sidecar_path)
        verify_sidecar(sidecar_path, archive_name, archive_digest)
        validate_bundle(version, target, archive_path)

        for name, url, digest in (
            (archive_name, expected_url, archive_digest),
            (sidecar_name, sidecar_url, sidecar_digest),
        ):
            entry = metadata.get(name)
            require(entry is not None, f"published release metadata is missing asset: {name}")
            require(entry.get("url") == url, f"published release URL mismatch for {name}: {entry.get('url')!r}")
            require(entry.get("digest") == f"sha256:{digest}", f"published release digest mismatch for {name}")
            if "state" in entry:
                require(entry.get("state") == "uploaded", f"published release asset is not uploaded: {name}")

        digests[target] = archive_digest

    return digests


def render_formula(version: str, digests: dict[str, str]) -> str:
    formula = FORMULA_TEMPLATE
    formula = formula.replace("__VERSION__", version)
    formula = formula.replace("__SHA_MACOS_AARCH64__", digests["macos-aarch64"])
    formula = formula.replace("__SHA_LINUX_X86_64__", digests["linux-x86_64"])
    formula = formula.replace("__SHA_LINUX_AARCH64__", digests["linux-aarch64"])
    require("__" not in formula, "unexpanded formula placeholder")
    return formula


def version_tuple(version: str) -> tuple[int, int, int]:
    return tuple(int(part) for part in version.split("."))  # type: ignore[return-value]


def write_formula_atomic(path: Path, content: str) -> None:
    directory = path.parent
    handle = tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", newline="\n", dir=directory, prefix=".agenturm-formula.", delete=False)
    temporary = Path(handle.name)
    try:
        with handle:
            handle.write(content)
            handle.flush()
            os.fsync(handle.fileno())
        os.chmod(temporary, 0o644)
        os.replace(temporary, path)
    finally:
        if temporary.exists():
            temporary.unlink()


def stage_formula(version: str, release_dir: Path, release_assets: Path, tap_dir: Path) -> str:
    digests = verify_release(version, release_dir, release_assets)
    formula = render_formula(version, digests)

    require(tap_dir.is_dir() and not tap_dir.is_symlink(), f"tap checkout is missing or is a symbolic link: {tap_dir}")
    formula_dir = tap_dir / "Formula"
    require(formula_dir.is_dir() and not formula_dir.is_symlink(), f"tap checkout lacks a regular Formula directory: {formula_dir}")
    formula_path = formula_dir / "agenturm.rb"
    if formula_path.exists() or formula_path.is_symlink():
        existing = read_regular_file(formula_path, "tap formula").decode("utf-8")
        versions = EXISTING_VERSION_RE.findall(existing)
        require(len(versions) == 1, "existing tap formula must declare exactly one version")
        existing_version = versions[0]
        if existing == formula:
            return f"unchanged {version}"
        if version_tuple(existing_version) > version_tuple(version):
            raise VerificationError(f"refusing to downgrade tap formula from {existing_version} to {version}")
        if version_tuple(existing_version) == version_tuple(version):
            raise VerificationError(f"existing tap formula for {version} differs from the verified release")
        write_formula_atomic(formula_path, formula)
        return f"updated {existing_version} -> {version}"

    write_formula_atomic(formula_path, formula)
    return f"created {version}"


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", required=True, help="exact X.Y.Z release version")
    parser.add_argument("--release-dir", required=True, type=Path, help="directory containing downloaded release archives and sidecars")
    parser.add_argument("--release-assets", required=True, type=Path, help="gh release view --json assets metadata file")
    parser.add_argument("--tap-dir", required=True, type=Path, help="local abhishekash/homebrew-tap checkout")
    args = parser.parse_args(argv)
    try:
        status = stage_formula(args.version, args.release_dir, args.release_assets, args.tap_dir)
    except VerificationError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1
    print(status)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
