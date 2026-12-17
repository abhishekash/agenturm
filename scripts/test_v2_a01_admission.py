"""Set AGENTURM_A01_BINARY_DIR to run acceptance against built Agenturm binaries."""

from contextlib import closing, ExitStack, suppress
import json
import os
from pathlib import Path
import shlex
import signal
import socket
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

import storage_v2_fixtures as fixtures
from storage_v2 import workspace


class WorkspaceTests(unittest.TestCase):
    def test_v2_a01_safety_untrusted_ancestor_blocks_writes(self):
        with tempfile.TemporaryDirectory() as tmp:
            untrusted = Path(tmp).resolve() / "shared"
            untrusted.mkdir(mode=0o700)
            parent = untrusted / "nested"
            parent.mkdir()
            untrusted.chmod(0o777)
            root = parent / "run"
            with self.assertRaisesRegex(ValueError, "untrusted.*ancestor"):
                with workspace.reserve_root(*workspace.directory_candidate(root)):
                    self.fail("reserved a workspace below a replaceable ancestor")
            self.assertFalse(root.exists())

    def test_v2_a01_safety_became_untrusted_blocks_spawn(self):
        with tempfile.TemporaryDirectory() as tmp:
            ancestor = Path(tmp).resolve() / "ancestor"
            ancestor.mkdir(mode=0o700)
            with self.assertRaisesRegex(ValueError, "untrusted.*ancestor"):
                with workspace.reserve_root(*workspace.directory_candidate(ancestor / "run")) as area:
                    env = area.environment()
                    with area.create_file("child.log") as stream:
                        ancestor.chmod(0o770)
                        with patch.object(workspace.subprocess, "Popen",
                                          side_effect=AssertionError("unexpected spawn")) as start:
                            try:
                                with workspace.managed(
                                    [sys.executable, "-c", "pass"], area=area, env=env,
                                    log=workspace.BoundedLog(stream),
                                ):
                                    self.fail("started beneath a newly writable ancestor")
                            finally:
                                start.assert_not_called()

    def test_v2_a01_safety_home_compares_directory_identity(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve() / "candidate"
            root.mkdir(mode=0o700)
            home = root / "operator-home"
            home.mkdir(mode=0o700)
            alternate = root / "OPERATOR-HOME"
            # Model a case-insensitive lookup on Linux; on a case-insensitive
            # filesystem the alternate spelling is a real lookup already.
            real_stat = Path.stat

            def casefold_stat(path, *args, **kwargs):
                return real_stat(home if path == alternate else path, *args, **kwargs)

            with patch.dict(os.environ, HOME=str(alternate)), patch.object(Path, "stat", casefold_stat):
                for candidate in (home, home / "new", root):
                    with self.subTest(candidate=candidate), self.assertRaisesRegex(ValueError, "HOME"):
                        workspace.directory_candidate(candidate)
            self.assertEqual(list(home.iterdir()), [])

    def test_v2_a01_safety_home_alias_on_case_insensitive_filesystem(self):
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp).resolve() / "operator-home"
            home.mkdir(mode=0o700)
            alternate = home.with_name("OPERATOR-HOME")
            if not alternate.exists():
                self.skipTest("scratch filesystem is case-sensitive")
            with patch.dict(os.environ, HOME=str(home)):
                for candidate in (alternate, alternate / "new"):
                    with self.subTest(candidate=candidate), self.assertRaisesRegex(ValueError, "HOME"):
                        workspace.directory_candidate(candidate)

    def test_v2_a01_safety_system_tmp_accepts_private_workspace(self):
        with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
            path = Path(tmp) / "run"
            with workspace.reserve_root(*workspace.directory_candidate(path)) as area:
                self.assertEqual(area.path, path.resolve())
                self.assertTrue(area.db.is_file())

    def test_v2_a01_safety_darwin_temp_layout(self):
        alias_targets = {Path("/var"): "private/var", Path("/tmp"): "/private/tmp"}
        default = Path("/var/folders/ab/token/T/run")
        with ExitStack() as stack:
            stack.enter_context(patch.object(workspace.sys, "platform", "darwin"))
            stack.enter_context(patch.object(Path, "is_symlink", autospec=True,
                                             side_effect=lambda path: path in alias_targets))
            stack.enter_context(patch.object(Path, "lstat", return_value=SimpleNamespace(st_uid=0)))
            stack.enter_context(patch.object(workspace.os, "readlink",
                                             side_effect=alias_targets.__getitem__))
            self.assertEqual(workspace.system_temp_path(default),
                             Path("/private/var/folders/ab/token/T/run"))
            self.assertEqual(workspace.system_temp_path(Path("/tmp/run")), Path("/private/tmp/run"))
            alias_targets[Path("/var")] = "/untrusted/var"
            with self.assertRaisesRegex(ValueError, "untrusted Darwin"):
                workspace.system_temp_path(default)
        with tempfile.TemporaryDirectory() as tmp:
            parent = Path(tmp).resolve()
            # Model the standard mode layout: system ancestors and a private
            # per-user folder and T. Ownership policies are tested separately.
            for part, mode in (("private", 0o755), ("var", 0o755), ("folders", 0o755),
                               ("ab", 0o755), ("token", 0o700), ("T", 0o700)):
                parent /= part
                parent.mkdir(mode=mode)
                parent.chmod(mode)
            with workspace.reserve_root(*workspace.directory_candidate(parent / "run")) as area:
                self.assertTrue(area.db.is_file())
        self.assertTrue(workspace.trusted_directory(SimpleNamespace(st_uid=0, st_mode=0o1777)))
        self.assertTrue(workspace.trusted_directory(SimpleNamespace(st_uid=0, st_mode=0o755)))
        self.assertFalse(workspace.trusted_directory(SimpleNamespace(st_uid=0, st_mode=0o777)))
        other_uid = os.getuid() + 1
        self.assertFalse(workspace.trusted_directory(SimpleNamespace(st_uid=other_uid, st_mode=0o1777)))

    def test_v2_a01_cli_sigterm_unwinds_child_group(self):
        with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
            root = Path(tmp).resolve()
            address = root / "ready"
            binaries = root / "bin"
            binaries.mkdir()
            mock_agenturm = binaries / "agenturm"
            mock_agenturm.write_text(
                f"#!{sys.executable}\n"
                "import os, signal, socket, subprocess, sys, time\n"
                "signal.signal(signal.SIGTERM, signal.SIG_IGN)\n"
                "if sys.argv[1] != 'grandchild':\n"
                "    subprocess.Popen([sys.executable, __file__, 'grandchild'], "
                "stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)\n"
                "peer = socket.socket(socket.AF_UNIX)\n"
                f"peer.connect({str(address)!r})\n"
                "peer.sendall(f'{os.getpgrp()}\\n'.encode())\n"
                "time.sleep(30)\n", encoding="utf-8",
            )
            mock_agenturm.chmod(0o700)
            (binaries / "agenturm-plugin-host").symlink_to(mock_agenturm)
            listener = stack.enter_context(socket.socket(socket.AF_UNIX))
            listener.bind(str(address))
            listener.listen(2)
            listener.settimeout(5)
            command = [sys.executable, "-B", fixtures.__file__, "--work-dir", str(root / "run"),
                       "--binary-dir", str(binaries), "--fixture", "tiny-smoke"]
            launcher = stack.enter_context(subprocess.Popen(
                command, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            ))
            groups = set()
            try:
                peers = []
                for _ in range(2):
                    peer, _ = listener.accept()
                    peers.append(stack.enter_context(peer))
                    peer.settimeout(5)
                    with peer.makefile("rb") as handshake:
                        group = int(handshake.readline(32))
                        self.assertNotEqual(group, os.getpgrp())
                        groups.add(group)
                self.assertEqual(len(groups), 1)
                launcher.send_signal(signal.SIGTERM)
                stdout, stderr = launcher.communicate(timeout=15)
                self.assertEqual(launcher.returncode, 128 + signal.SIGTERM, stderr)
                self.assertIn(b"SIGTERM", stderr)
                self.assertEqual(stdout, b"")
                for peer in peers:
                    self.assertEqual(peer.recv(1), b"")
            finally:
                if launcher.poll() is None:
                    launcher.kill()
                for group in groups:
                    with suppress(ProcessLookupError):
                        os.killpg(group, signal.SIGKILL)

    def test_v2_a01_collection_times_out_only_without_progress(self):
        area, process, conn, clock = Mock(), Mock(), Mock(), Mock()
        now = 0

        def advance(_):
            nonlocal now
            now += 60

        process.poll.return_value = None
        clock.monotonic.side_effect = lambda: now
        clock.sleep.side_effect = advance
        with patch.object(fixtures, "read_db", return_value=conn), patch.object(fixtures, "time", clock):
            conn.execute.side_effect = [
                [(owner, str(cursor)) for owner in fixtures.SOURCE_IDS] for cursor in (0, 256, 512, 520)
            ]
            fixtures.wait_for_sources(area, process, 520)
            self.assertEqual(now, 180)

            conn.execute.side_effect = None
            conn.execute.return_value = [(owner, "256") for owner in fixtures.SOURCE_IDS]
            with self.assertRaisesRegex(ValueError, "did not drain.*256"):
                fixtures.wait_for_sources(area, process, 520)

    def test_v2_a01_safety_root_replaced_before_reservation(self):
        with tempfile.TemporaryDirectory() as tmp:
            parent = Path(tmp).resolve()
            root = parent / "run"
            root.mkdir(mode=0o700)
            path, before = workspace.directory_candidate(root)
            root.rename(parent / "original")
            root.mkdir(mode=0o700)
            with self.assertRaisesRegex(ValueError, "changed during reservation"):
                with workspace.reserve_root(path, before):
                    self.fail("reserved the replacement directory")
            self.assertEqual(list(root.iterdir()), [])

    def test_v2_a01_safety_replaced_paths_block_spawn(self):
        for replacement in ("root", "database"):
            with self.subTest(replacement=replacement), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp).resolve() / "run"
                with self.assertRaisesRegex(ValueError, "replaced"):
                    with workspace.reserve_root(*workspace.directory_candidate(root)) as area:
                        env = area.environment()
                        with area.create_file("child.log") as stream:
                            if replacement == "root":
                                root.rename(root.with_name("original"))
                                root.mkdir(mode=0o700)
                            else:
                                area.db.rename(root / "original.sqlite")
                                area.db.symlink_to(root / "original.sqlite")
                            with patch.object(workspace.subprocess, "Popen") as start:
                                try:
                                    with workspace.managed(
                                        [sys.executable, "-c", "pass"], area=area, env=env,
                                        log=workspace.BoundedLog(stream),
                                    ):
                                        self.fail("started from a replaced output path")
                                finally:
                                    start.assert_not_called()
                if replacement == "root":
                    self.assertEqual(list(root.iterdir()), [])
                else:
                    self.assertEqual((root / "original.sqlite").stat().st_size, 0)

    def test_v2_a01_child_output_is_drained_and_capped(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve() / "run"
            with workspace.reserve_root(*workspace.directory_candidate(root)) as area:
                env = area.environment()
                with area.create_file("child.log") as stream:
                    script = (
                        "import sys; sys.stdout.buffer.write(b'x' * 2097152); "
                        "sys.stderr.buffer.write(b'y' * 2097152)"
                    )
                    with workspace.managed([sys.executable, "-c", script], area=area, env=env,
                                           log=workspace.BoundedLog(stream)) as (child, _):
                        self.assertEqual(child.wait(timeout=5), 0)
                self.assertEqual((root / "child.log").stat().st_size, workspace.LOG_BYTES)

    def test_v2_a01_readiness_partial_line_times_out(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve() / "run"
            with workspace.reserve_root(*workspace.directory_candidate(root)) as area:
                env = area.environment()
                with area.create_file("child.log") as stream:
                    script = "import os, time; os.write(1, b'partial'); time.sleep(20)"
                    with self.assertRaisesRegex(ValueError, "readiness timed out"):
                        with workspace.managed(
                            [sys.executable, "-c", script], area=area, env=env,
                            log=workspace.BoundedLog(stream), ready_timeout=1,
                        ):
                            self.fail("accepted a partial readiness line")
                self.assertEqual((root / "child.log").read_bytes(), b"partial")


@unittest.skipUnless(os.environ.get("AGENTURM_A01_BINARY_DIR"),
                     "binary acceptance not run: set AGENTURM_A01_BINARY_DIR")
class BinaryFixtureTests(unittest.TestCase):
    @classmethod
    def run_fixture(cls, fixture, label, *, seed=35035, binary_dir=None, root=None, env=None):
        return subprocess.run(
            [sys.executable, "-B", fixtures.__file__, "--work-dir", str(root or cls.parent / label),
             "--binary-dir", str(binary_dir or cls.binaries), "--fixture", fixture,
             "--seed", str(seed)],
            text=True, capture_output=True, timeout=30, env=env,
        )

    @classmethod
    def setUpClass(cls):
        temporary = tempfile.TemporaryDirectory()
        cls.addClassCleanup(temporary.cleanup)
        cls.parent = Path(temporary.name).resolve()
        cls.binaries = Path(os.environ["AGENTURM_A01_BINARY_DIR"]).resolve(strict=True)
        cls.reports = {}
        profiles = ("tiny", "standard", "large", "tool-heavy", "telemetry-heavy", "payload-heavy",
                    "long-id")
        for mode in profiles:
            fixture = mode + "-smoke"
            result = cls.run_fixture(fixture, fixture)
            if result.returncode:
                raise AssertionError(f"{fixture} exit {result.returncode}: {result.stderr}")
            cls.reports[fixture] = json.loads(result.stdout)

    def test_v2_a01_counts_binary_smoke_profiles(self):
        expected = {
            # producer records, retained rows, distinct scoped events, corrections, sessions
            "tiny-smoke": (20, 20, 20, 0, 4),
            "standard-smoke": (520, 520, 518, 2, 4),
            "large-smoke": (1032, 1032, 1028, 4, 8),
            "tool-heavy-smoke": (532, 532, 532, 0, 4),
            "telemetry-heavy-smoke": (40, 60, 60, 0, 4),
            "payload-heavy-smoke": (40, 80, 80, 0, 4),
            "long-id-smoke": (518, 518, 518, 0, 4),
        }
        self.assertEqual(set(self.reports), set(expected))
        for fixture, wanted in expected.items():
            with self.subTest(fixture=fixture):
                counts = self.reports[fixture]["counts"]
                self.assertEqual(tuple(counts[field] for field in (
                    "producer_records", "observations", "distinct_scoped_events", "corrections",
                    "sessions",
                )), wanted)
        self.assertEqual(self.reports["tool-heavy-smoke"]["counts"]["tool_turns"], 266)
        self.assertEqual(self.reports["tiny-smoke"]["logical_sha256"],
                         "4fba373a93ce8bdb43f57395079fede2fdd07e4e6301d53b0877c02b2ad9bc40")
        self.assertEqual(self.reports["telemetry-heavy-smoke"]["counts"]["by_kind"],
                         {"metric_point": 20, "trace_span": 20, "trace_span_summary": 20})
        payload = self.reports["payload-heavy-smoke"]["counts"]
        self.assertEqual((payload["payload_items"], payload["payload_rows"], payload["payload_bytes"]),
                         (20, 40, 163840))
        coverage = self.reports["long-id-smoke"]["coverage"]
        self.assertEqual((coverage["long_event_id_bytes"], coverage["long_session_id_bytes"]),
                         (255, 511))

    def test_v2_a01_repeat_binary_archives(self):
        for fixture in ("standard-smoke", "telemetry-heavy-smoke", "payload-heavy-smoke"):
            with self.subTest(fixture=fixture):
                original = self.reports[fixture]["logical_sha256"]
                same = self.run_fixture(fixture, fixture + "-same")
                other = self.run_fixture(fixture, fixture + "-other", seed=35036)
                self.assertEqual(same.returncode, 0, same.stderr)
                self.assertEqual(other.returncode, 0, other.stderr)
                self.assertEqual(json.loads(same.stdout)["logical_sha256"], original)
                self.assertNotEqual(json.loads(other.stdout)["logical_sha256"], original)

    def test_v2_a01_scope_binary_archive_keys(self):
        db = self.parent / "standard-smoke" / "history.sqlite"
        with closing(fixtures.read_db(db)) as conn:
            owners = list(conn.execute(
                "SELECT source_id FROM agenturm_session_summaries WHERE session_id='session-0000' "
                "ORDER BY source_id LIMIT 3"
            ))
            self.assertEqual(owners, [("fixture.storage-a",), ("fixture.storage-b",)])
            for owner, in owners:
                keys = list(conn.execute(
                    "SELECT event_id, revision FROM agenturm_observations WHERE source_id=? "
                    "ORDER BY event_id, revision LIMIT 261", (owner,),
                ))
                wanted = [(f"fixture-event-{i:09d}", 0) for i in range(260)]
                wanted[256] = ("fixture-event-000000255", 1)
                self.assertEqual(keys, wanted)

    def test_v2_a01_safety_binary_invocation_control(self):
        binaries = self.parent / "marked-binaries"
        binaries.mkdir()
        marker = self.parent / "invoked"
        executable = binaries / "agenturm"
        executable.write_text(
            f"#!/bin/sh\n: > {shlex.quote(str(marker))}\n"
            f"exec {shlex.quote(str(self.binaries / 'agenturm'))} \"$@\"\n", encoding="utf-8",
        )
        executable.chmod(0o700)
        (binaries / "agenturm-plugin-host").symlink_to(self.binaries / "agenturm-plugin-host")
        operator_home = self.parent / "operator-home"
        operator_home.mkdir()
        occupied = self.parent / "occupied-binary"
        occupied.mkdir()
        archive = occupied / "history.sqlite"
        archive.write_bytes(b"sentinel")
        escaped = self.parent / "escaped"
        escaped.symlink_to(occupied)
        for path, error in ((occupied, "empty"), (escaped, "symlink"), (operator_home, "HOME")):
            with self.subTest(path=path):
                result = self.run_fixture("tiny-smoke", "", binary_dir=binaries, root=path,
                                          env={**os.environ, "HOME": str(operator_home)})
                self.assertEqual(result.returncode, 1)
                self.assertIn(error, result.stderr)
                self.assertFalse(marker.exists())
        self.assertEqual(archive.read_bytes(), b"sentinel")
        self.assertEqual(list(operator_home.iterdir()), [])
        result = self.run_fixture("tiny-smoke", "sibling", binary_dir=binaries)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(marker.exists())

    def test_v2_a01_counts_rejects_incorrect_retained_facts(self):
        read = fixtures.retained_facts

        def verify_corruption(fixture, condition, mutate, reason):
            def rows(conn, owner):
                changed = False
                for row in read(conn, owner):
                    if not changed and condition(row):
                        changed = True
                        yield from mutate(row)
                    else:
                        yield row

            db = self.parent / fixture / "history.sqlite"
            with patch.object(fixtures, "retained_facts", rows):
                with self.assertRaisesRegex(ValueError, reason):
                    fixtures.verify(db, fixtures.FIXTURES[fixture], 35035)

        def is_result(row):
            return row[8]["kind"] == "tool" and row[8]["result"] != "started"

        def uncorrected(row):
            yield (*row[:8], {**row[8], "input_tokens": (row[8]["input_tokens"] - 1) % 4093}, None)

        verify_corruption("tool-heavy-smoke", is_result,
                          lambda row: [(*row[:8], {**row[8], "result": "started"}, None)],
                          "retained fact mismatch")
        verify_corruption("tool-heavy-smoke", is_result,
                          lambda row: [(*row[:5], None, None, None, *row[8:])],
                          "retained fact mismatch")
        verify_corruption("tool-heavy-smoke", is_result, lambda row: [], "event key mismatch")
        verify_corruption("standard-smoke", lambda row: row[1] > 0, uncorrected,
                          "retained fact mismatch")
        for key_part, value in ((1, "b" * 64), (2, "1699999999999999990")):
            def wrong_metric(row):
                key = row[0].split(":")
                key[key_part] = value
                yield (":".join(key), *row[1:])

            verify_corruption("telemetry-heavy-smoke", lambda row: row[8]["kind"] == "metric_point",
                              wrong_metric, "event key mismatch")
        for value in (False, 0.0):
            with self.subTest(wrong_metric_flags=value):
                verify_corruption(
                    "telemetry-heavy-smoke", lambda row: row[8]["kind"] == "metric_point",
                    lambda row: [(*row[:8], {**row[8], "flags": value}, row[9])],
                    "retained fact mismatch",
                )
        verify_corruption("payload-heavy-smoke", lambda row: row[9] is not None,
                          lambda row: [(*row[:9], {**row[9], "input": "z" * 2048})],
                          "retained fact mismatch")
        verify_corruption("payload-heavy-smoke", lambda row: "parent_span_id" in row[8],
                          lambda row: [(*row[:8], {**row[8], "parent_span_id": "f" * 16}, row[9])],
                          "retained fact mismatch")
