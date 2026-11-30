#!/usr/bin/env python3
"""Exercise two release binaries in real, private WezTerm GUI windows on Apple Silicon."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import subprocess
import tempfile
import time

from fixture import CANARY, seed


def require(condition, reason):
    if not condition:
        raise RuntimeError(reason)


def screen_styles(attributed):
    """Read underline, reverse and RGB backgrounds from WezTerm's attributed screen export."""
    underline = reverse = False
    underlined, reversed_text, backgrounds = [], [], set()
    for part in re.split(r"(\x1b\[[0-9;:]*m)", attributed):
        if not re.fullmatch(r"\x1b\[[0-9;:]*m", part):
            underlined.append(part if underline else " ")
            reversed_text.append(part if reverse else " ")
            continue
        codes = iter(part[2:-1].split(";"))
        for code in codes:
            n, *sub = code.split(":")
            if n in ("", "0"):
                underline = reverse = False
            elif n in ("4", "24"):
                underline = n == "4" and sub != ["0"]
            elif n in ("7", "27"):
                reverse = n == "7"
            elif n in ("38", "48", "58"):
                kind = sub[0] if sub else next(codes, "")
                count = {"2": 3, "5": 1}.get(kind, 0)
                color = sub[-count:] if sub else [next(codes, "") for _ in range(count)]
                if n == "48" and kind == "2":
                    backgrounds.add(tuple(map(int, color)))
    return "".join(underlined), "".join(reversed_text), backgrounds


def until(read, predicate, label, timeout=15):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        value = read()
        if predicate(value):
            return value
        time.sleep(0.08)
    raise RuntimeError("native terminal did not show " + label)


def capture(args, fixture, scratch, arm, binary, cols, rows, appearance):
    slug = f"{arm}-{appearance.lower()}-{cols}x{rows}"
    private = scratch / slug
    private.mkdir(mode=0o700)
    env = dict(fixture.env, LANG="en_US.UTF-8", TERM="xterm-256color", COLORTERM="truecolor")
    for key, name in [("XDG_CONFIG_HOME", "cfg"), ("XDG_RUNTIME_DIR", "run"), ("XDG_CACHE_HOME", "cache"),
                      ("XDG_DATA_HOME", "data"), ("XDG_STATE_HOME", "state"), ("TMPDIR", "tmp")]:
        directory = private / name
        directory.mkdir(mode=0o700)
        env[key] = str(directory)
    prefs = Path(env["XDG_CONFIG_HOME"]) / "agenturm-rust"
    prefs.mkdir()
    (prefs / "ui.json").write_text(json.dumps({"theme": "Observation" if appearance == "Mono" else appearance}))
    if appearance == "Mono":
        env["NO_COLOR"] = "1"

    config = private / "wezterm.lua"
    config.write_text("""local w = require 'wezterm'
w.on('format-window-title', function() return 'Agenturm synthetic fixture' end)
return { font = w.font 'Menlo', font_size = 12.0, front_end = 'Software',
  enable_tab_bar = false, window_decorations = 'NONE', check_for_updates = false,
  window_padding = {left=0,right=0,top=0,bottom=0}, scrollback_lines = 0,
  exit_behavior = 'Close', initial_cols = %d, initial_rows = %d }
""" % (cols, rows))
    handoff = private / "pane"
    # Accept only the socket and pane reported from inside our own GUI's initial child.
    start = 'umask 077; printf "%s\\n%s\\n" "$WEZTERM_UNIX_SOCKET" "$WEZTERM_PANE" > "$1"; shift; exec "$@"'
    cmd = [args.wezterm_bin / "wezterm-gui", "--config-file", config, "start", "--always-new-process",
           "--no-auto-connect", "--cwd", fixture.home, "--", "/bin/sh", "-c", start, "fixture", handoff,
           "/usr/bin/env", "-i", *(f"{k}={v}" for k, v in env.items()), binary, "cockpit", "--db", fixture.db]
    gui = subprocess.Popen(cmd, cwd=fixture.home, env=env, stdin=subprocess.DEVNULL)
    try:
        def identity():
            require(gui.poll() is None, f"{slug}: native GUI exited ({gui.returncode})")
            return handoff.read_text().splitlines() if handoff.is_file() else []

        socket, pane = until(identity, lambda values: len(values) == 2, slug + " private GUI pane", 30)
        require(Path(socket).name == f"gui-sock-{gui.pid}" and Path(socket).is_socket() and pane.isdecimal(),
                "unexpected GUI socket or pane; refusing to attach")
        cli_env = dict(env, WEZTERM_UNIX_SOCKET=socket, WEZTERM_PANE=pane)
        cli = [args.wezterm_bin / "wezterm", "--config-file", config, "cli", "--no-auto-start"]

        def control(*params, keys=None):
            return subprocess.run([*cli, *params], input=keys, check=True, capture_output=True,
                                  env=cli_env, text=True, timeout=5).stdout

        def screen(styled=False):
            text = control("get-text", "--pane-id", pane, *(["--escapes"] if styled else []))
            require(CANARY not in text, "private fixture canary visible; refusing capture")
            return text

        def key(value):
            control("send-text", "--pane-id", pane, "--no-paste", keys=value)

        def roster(text):
            return ("Checkout review" in text and "Loading task details" not in text and
                    "Command palette" not in text and any("›" in row and "Checkout review" in row for row in text.splitlines()))

        until(screen, roster, slug + " selected fixture task")
        panes = json.loads(control("list", "--format", "json"))
        require(len(panes) == 1 and str(panes[0]["pane_id"]) == pane, "unexpected mux topology")
        size = panes[0]["size"]
        require((size["cols"], size["rows"]) == (cols, rows), f"native grid {size} != {cols}x{rows}")

        def save(view, text):
            path = args.output / f"{slug}-{view}.png"
            pixels = subprocess.check_output([args.capture_window, str(gui.pid), str(cols), str(rows), path],
                                             text=True, timeout=10).strip()
            (args.output / f"{slug}-{view}.txt").write_text(text)
            return {"view": view, "png": path.name, "pixels": pixels,
                    "sha256": hashlib.sha256(path.read_bytes()).hexdigest()}

        text = screen()
        require("[All 5]" in text and "支払い" in text and "Ready" in text, "scope, Unicode or lifecycle missing")
        if cols == 120:
            require("Selected task" in text, "wide preview missing")
        selected = next(i for i, row in enumerate(text.splitlines(), 1) if "›" in row and "Checkout review" in row)
        underlined, reversed_text, backgrounds = screen_styles(screen(styled=True))
        if arm == "after":
            require("1 Agents" in underlined and "2 Activity" not in underlined, "incorrect native destination styling")
            if appearance == "Mono":
                require(not backgrounds and "Checkout review" in reversed_text, "monochrome selection lost its reverse")
            else:
                canvas = (255, 255, 255) if appearance == "Bright" else (21, 26, 23)
                require(canvas in backgrounds, f"{appearance} canvas missing from attributed screen")
            require("◇ Ready" in text and "[1 Agents]" not in text, "state and destination cues conflated")
        else:
            require("[1 Agents]" in text, "baseline is not the previous renderer")
        if cols == 80:
            require(selected == (8 if arm == "after" else 9), f"{slug}: first task painted on row {selected}")
        frames = [save("agents", text)]
        if (cols, rows) == (80, 24):
            key(":")
            palette = until(screen, lambda t: "Command palette" in t and "Search" in t, slug + " palette")
            frames.append(save("palette", palette))
            key("\x1b")
            restored = until(screen, roster, slug + " roster restoration")
            def identity_line(value):
                return re.sub(r"\b\d+[smh] ago\b", "<age>", value.splitlines()[selected - 1])
            require(identity_line(restored) == identity_line(text), "overlay dismissal changed the selected task")
        key("q")
        return {"arm": arm, "appearance": appearance, "cols": cols, "rows": rows,
                "selected_row": selected, "frames": frames}
    finally:
        if gui.poll() is None:
            gui.terminate()
            try:
                gui.wait(timeout=4)
            except subprocess.TimeoutExpired:
                gui.kill()
                gui.wait()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate_bin_dir", type=Path)
    parser.add_argument("--wezterm-bin", type=Path, required=True)
    parser.add_argument("--capture-window", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    require(platform.system() == "Darwin" and platform.machine() == "arm64", "requires native Apple Silicon macOS")
    args.output.mkdir(parents=True, exist_ok=True)
    require(not any(args.output.iterdir()), "output directory must be empty")
    args.wezterm_bin = args.wezterm_bin.resolve(strict=True)
    args.capture_window = args.capture_window.resolve(strict=True)
    bins = args.candidate_bin_dir.resolve(strict=True)
    arms = [("before", args.baseline.resolve(strict=True)), ("after", bins / "agenturm")]
    results = []
    with tempfile.TemporaryDirectory(dir="/tmp", prefix="ag-viz-") as work:
        root = Path(work)
        home = root / "archive"
        home.mkdir()
        fixture = seed(home, bins)
        for cols, rows, theme in [(80, 24, "Observation"), (60, 18, "Observation"), (120, 24, "Observation"),
                                  (80, 24, "Bright"), (80, 24, "Mono")]:
            for arm, binary in arms:
                print(f"{arm} {theme} {cols}x{rows}", flush=True)
                results.append(capture(args, fixture, root, arm, binary, cols, rows, theme))
            require(results[-1]["frames"][0]["sha256"] != results[-2]["frames"][0]["sha256"], "identical before/after raster")
    receipt = {"macOS": platform.mac_ver()[0], "arch": platform.machine(), "font": "Menlo 12",
               "emulator": subprocess.check_output([args.wezterm_bin / "wezterm", "--version"], text=True).strip(),
               "captures": results}
    (args.output / "receipt.json").write_text(json.dumps(receipt, indent=2) + "\n")


if __name__ == "__main__":
    main()
