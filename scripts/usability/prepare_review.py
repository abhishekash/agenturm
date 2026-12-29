#!/usr/bin/env python3
"""Prepare disposable synthetic archives for the blinded cockpit human review.

This only creates fixtures and prints launch commands. It records no timings or
answers; human reviewers fill in the sheet described in
docs/usability/cockpit-human-review.md.
"""

import argparse
import shlex
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from failure_stories import recovered_fixture
from fixture import seed


def launch(bin_dir, root):
    binary = (bin_dir / "agenturm").resolve()
    home = root.resolve()
    env = {
        "HOME": str(home),
        "XDG_CONFIG_HOME": str(home / ".config"),
        "XDG_STATE_HOME": str(home / ".local/state"),
        "XDG_DATA_HOME": str(home / ".local/share"),
        "XDG_CACHE_HOME": str(home / ".cache"),
        "XDG_RUNTIME_DIR": str(home / "runtime"),
        "TMPDIR": str(home / "tmp"),
        "PATH": "/usr/bin:/bin",
        "TERM": "xterm-256color",
        "LANG": "C.UTF-8",
    }
    for directory in (home / ".config", home / ".local/state", home / ".local/share",
                      home / ".cache", home / "runtime", home / "tmp"):
        directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    prefix = " ".join(f"{key}={shlex.quote(value)}" for key, value in env.items())
    return f"{prefix} {shlex.quote(str(binary))} cockpit --db {shlex.quote(str(home / 'history.sqlite'))}"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", required=True, type=Path,
                        help="directory with Agenturm, plugin host, and Pi/Claude adapter")
    parser.add_argument("--root", required=True, type=Path,
                        help="new or empty directory for synthetic review fixtures")
    args = parser.parse_args()
    root = args.root.resolve()
    if root.exists() and any(root.iterdir()):
        parser.error(f"review root must be new or empty: {root}")
    root.mkdir(parents=True, exist_ok=True)
    same_title = root / "same-title"
    recovered = root / "recovered"
    same_title.mkdir()
    recovered.mkdir()
    seed(str(same_title), args.bin_dir)
    recovered_fixture(str(recovered), args.bin_dir)
    print("Synthetic review fixtures prepared; no answers or timings were recorded.")
    print("\nSame-title tasks and review chronology:")
    print(launch(args.bin_dir, same_title))
    print("\nRecovered completed run with a recorded failure:")
    print(launch(args.bin_dir, recovered))


if __name__ == "__main__":
    main()
