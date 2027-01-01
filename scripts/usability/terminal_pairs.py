#!/usr/bin/env python3
"""Capture before/after release frames from an offscreen Linux VTE, not the desktop.

Optional reviewer tool: GTK 3, VTE 0.76+, PyGObject, DejaVu Sans Mono, tmux.
Only a newly seeded synthetic archive is accepted. No screen capture permission,
clipboard, actual user home, inherited tmux socket or external service is used.
"""
import argparse
from pathlib import Path
import shlex
import subprocess
import tempfile
import time

import gi
gi.require_version("Gtk", "3.0")
gi.require_version("Vte", "2.91")
from gi.repository import Gtk, Vte, Pango, GLib

from fixture import CANARY, seed


def pump(duration):
    end = time.monotonic() + duration
    while time.monotonic() < end:
        while Gtk.events_pending():
            Gtk.main_iteration_do(False)
        time.sleep(.005)


def capture(binary, fixture, arm, mode, cols, rows, output):
    term = Vte.Terminal()
    term.set_font(Pango.FontDescription("DejaVu Sans Mono 11"))
    term.set_scrollback_lines(0)
    win = Gtk.OffscreenWindow()
    win.add(term)
    win.show_all()
    pump(.12)
    pad = term.get_style_context().get_padding(Gtk.StateFlags.NORMAL)
    size = (term.get_char_width() * cols + pad.left + pad.right,
            term.get_char_height() * rows + pad.top + pad.bottom)
    term.set_size_request(*size)
    win.resize(*size)
    pump(.12)
    if (term.get_column_count(), term.get_row_count()) != (cols, rows):
        raise RuntimeError(f"VTE could not allocate {cols}×{rows}")

    home = fixture.home
    env = dict(fixture.env, TERM="xterm-256color", COLORTERM="truecolor")
    for name, path in [("XDG_CONFIG_HOME", ".config"), ("XDG_STATE_HOME", ".local/state"),
                       ("XDG_DATA_HOME", ".local/share"), ("XDG_CACHE_HOME", ".cache"),
                       ("XDG_RUNTIME_DIR", "runtime"), ("TMPDIR", "tmp")]:
        (home / path).mkdir(mode=0o700, parents=True, exist_ok=True)
        env[name] = str(home / path)
    command = [str(binary), "cockpit", "--db", str(fixture.db)]
    socket = home / "tmux.sock"
    if mode == "tmux":
        config = home / "tmux.conf"
        config.write_text("set -g status off\nset -g default-terminal tmux-256color\n"
                          "set -as terminal-features ',xterm-256color:RGB'\n")
        command = ["tmux", "-S", str(socket), "-f", str(config), "new-session", shlex.join(command)]
    if mode == "mono":
        env["NO_COLOR"] = "1"
    argv = ["/usr/bin/env", "-i", *(f"{k}={v}" for k, v in env.items()), *command]
    def key(value):
        term.feed_child(value.encode())
    def expect(token):
        def matches(text):
            return token(text) if callable(token) else token in text

        for _ in range(125):
            pump(.04)
            text = term.get_text_format(Vte.Format.TEXT) or ""
            if matches(text):
                pump(.05)
                return
        label = getattr(token, "__name__", repr(token))
        raise RuntimeError(f"{arm} {mode} {cols}×{rows}: missing {label}")
    def inspector_open(text):
        # Navigation state, not a fixed risk heading: the session inspector
        # exposes its tabs once opened from the command center.
        return "Overview" in text and "Prompts" in text and "command center" not in text
    def save(label):
        if CANARY in term.get_text_format(Vte.Format.TEXT):
            raise RuntimeError("private payload canary visible; refusing capture")
        win.get_pixbuf().savev(str(output / f"{arm}-{mode}-{cols}x{rows}-{label}.png"), "png", [], [])

    try:
        term.spawn_sync(Vte.PtyFlags.DEFAULT, str(home), argv, None, GLib.SpawnFlags.DEFAULT,
                        None, None, None)
        expect("Checkout review")
        save("agents")
        if mode == "direct" and (cols, rows) == (80, 24):
            for keys, token, name in [
                (":", "Command palette", "palette"), ("\x1b", "command center", None),
                ("\x1bOQ", "Appearance", "appearance"), ("\x1b", "command center", None),
                ("?", "Help · Command center", "help"), ("\x1b", "command center", None),
                ("\r", inspector_open, "inspector"), ("1", "command center", None),
                ("P", "Inspect the checkout screenshot", "reader"), ("\x1b", "command center", None),
                ("b", "Saved tasks", "saved"), ("\x1b[3~", "Confirm deletion", "confirmation"),
                ("\x1b", "Saved tasks", None),
            ]:
                key(keys)
                expect(token)
                if name:
                    save(name)
        key("q")
        pump(.12)
    finally:
        if mode == "tmux" and socket.is_socket():
            subprocess.run(["tmux", "-S", str(socket), "kill-server"], stderr=subprocess.DEVNULL)
        win.destroy()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True, help="new or empty destination")
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    if any(args.output.iterdir()):
        parser.error("output directory must be empty")
    with tempfile.TemporaryDirectory(prefix="agenturm-vte-") as tmp:
        f = seed(tmp, args.bin_dir)
        for cols, rows, mode in [(80, 24, "direct"), (60, 18, "direct"), (120, 24, "direct"),
                                 (80, 24, "tmux"), (80, 24, "mono")]:
            for arm, binary in [("ref", args.baseline), ("new", args.candidate)]:
                capture(binary.resolve(strict=True), f, arm, mode, cols, rows, args.output)


if __name__ == "__main__":
    main()
