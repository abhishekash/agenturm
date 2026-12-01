#!/usr/bin/env python3
"""Compare native SwiftTerm/AppKit release frames using a new synthetic archive only."""
import argparse
import hashlib
import json
from pathlib import Path
import platform
import struct
import subprocess
import tempfile

from fixture import CANARY, seed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate_bin_dir", type=Path)
    parser.add_argument("--native-view", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if platform.system() != "Darwin" or platform.machine() != "arm64":
        parser.error("requires native Apple Silicon macOS")
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    if any(output.iterdir()):
        parser.error("output directory must be empty")
    driver = args.native_view.resolve(strict=True)
    bins = args.candidate_bin_dir.resolve(strict=True)
    arms = [("before", args.baseline.resolve(strict=True)), ("after", bins / "agenturm")]
    results = []
    with tempfile.TemporaryDirectory(prefix="ag-mac-") as work:
        root = Path(work)
        home = root / "archive"
        home.mkdir()
        f = seed(home, bins)
        (home / ".cockpit-visual-fixture").touch()
        # One archive; each emulator and cockpit gets fresh config, cache and preferences.
        for cols, rows, theme in [(80, 24, "Observation"), (60, 18, "Observation"), (120, 24, "Observation"),
                                  (80, 24, "Bright"), (80, 24, "Mono")]:
            for arm, binary in arms:
                slug = f"{arm}-{theme.lower()}-{cols}x{rows}"
                env = dict(f.env, LANG="en_US.UTF-8", TERM="xterm-256color", COLORTERM="truecolor",
                           AGENTURM_FIXTURE_CANARY=CANARY)
                for key in ("XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_RUNTIME_DIR", "XDG_STATE_HOME", "TMPDIR"):
                    p = root / slug / key
                    p.mkdir(parents=True, mode=0o700)
                    env[key] = str(p)
                prefs = Path(env["XDG_CONFIG_HOME"]) / "agenturm-rust"
                prefs.mkdir()
                (prefs / "ui.json").write_text(json.dumps({"theme": "Observation" if theme == "Mono" else theme}))
                if theme == "Mono":
                    env["NO_COLOR"] = "1"
                print(slug, flush=True)
                subprocess.run([driver, binary, str(cols), str(rows), output, slug],
                               env=env, cwd=home, timeout=40, check=True)
                frames = []
                for view in (["agents", "palette"] if cols == 80 else ["agents"]):
                    path = output / f"{slug}-{view}.png"
                    raw = path.read_bytes()
                    if raw[:8] != b"\x89PNG\r\n\x1a\n":
                        raise RuntimeError("native renderer did not produce PNG")
                    pixels = struct.unpack(">II", raw[16:24])
                    text = path.with_suffix(".txt").read_text()
                    if CANARY in text or len(text.splitlines()) != rows:
                        raise RuntimeError("private or incomplete frame")
                    frames.append({"view": view, "png": path.name, "pixels": list(pixels),
                                   "sha256": hashlib.sha256(raw).hexdigest()})
                roster = (output / f"{slug}-agents.txt").read_text().splitlines()
                selected = next(i for i, line in enumerate(roster, 1) if "›" in line and "Checkout review" in line)
                results.append(dict(arm=arm, appearance=theme, cols=cols, rows=rows, selected_row=selected, frames=frames))
            for a, b in zip(results[-2]["frames"], results[-1]["frames"], strict=True):
                if a["pixels"] != b["pixels"] or a["sha256"] == b["sha256"]:
                    raise RuntimeError("native pair has different geometry or identical pixels")
    receipt = {"macOS": platform.mac_ver()[0], "arch": platform.machine(), "font": "Menlo 12",
               "emulator": "SwiftTerm 1.10.1 · AppKit LocalProcessTerminalView",
               "captures": results}
    (output / "receipt.json").write_text(json.dumps(receipt, indent=2) + "\n")


if __name__ == "__main__":
    main()
