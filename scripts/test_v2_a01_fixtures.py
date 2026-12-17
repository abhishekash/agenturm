import hashlib
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import storage_v2_fixtures as fixtures
from storage_v2 import expected, source


def adapter_records(name, seed, source_id):
    profile = fixtures.FIXTURES[name]
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / "source.json").write_bytes(source.canonical(fixtures.source_config(profile, seed)))
        with subprocess.Popen(
            [sys.executable, "-B", source.__file__],
            env={"AGENTURM_PLUGIN_SOURCE_ROOT": str(root)},
            stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        ) as child:
            source.send(child.stdin, {"type": "hello"})
            assert source.receive(child.stdout)["plugin_id"] == source.PLUGIN_ID
            cursor = None
            while True:
                source.send(child.stdin, {
                    "type": "poll", "source_id": source_id, "cursor": cursor,
                    "max_records": 256,
                })
                reply = source.receive(child.stdout)
                assert reply["source_id"] == source_id
                assert len(reply["records"]) <= 256
                if not reply["records"]:
                    assert reply["cursor"] == cursor
                    break
                assert int(reply["cursor"]) == int(cursor or 0) + len(reply["records"])
                cursor = reply["cursor"]
                yield from reply["records"]
                source.send(child.stdin, {"type": "ack", "cursor": cursor})
            source.send(child.stdin, {"type": "stop"})
            assert child.wait(timeout=5) == 0


class FixtureTests(unittest.TestCase):
    def test_v2_a01_repeat(self):
        def digest(seed):
            digest = hashlib.sha256()
            for record in adapter_records("tiny-smoke", seed, fixtures.SOURCE_IDS[0]):
                digest.update(source.canonical(record) + b"\n")
            return digest.hexdigest()

        self.assertEqual(digest(35035), digest(35035))
        self.assertNotEqual(digest(35035), digest(35036))

    def test_v2_a01_scope(self):
        owners = {
            (owner, record["identity"]["session_id"])
            for owner in fixtures.SOURCE_IDS
            for record in adapter_records("tiny-smoke", 35035, owner)
        }
        self.assertEqual({owner for owner, session in owners if session == "session-0000"},
                         set(fixtures.SOURCE_IDS))
        self.assertEqual(len(owners), 4)

    def test_v2_a01_safety(self):
        with tempfile.TemporaryDirectory() as tmp:
            parent = Path(tmp).resolve()
            home = parent / "home"
            home.mkdir(mode=0o700)
            db_root = parent / "occupied"
            db_root.mkdir()
            db = db_root / "history.sqlite"
            db.write_bytes(b"untouched")
            escape = parent / "escape"
            escape.mkdir()
            link = parent / "link"
            link.symlink_to(escape, target_is_directory=True)
            for target, reason in ((db_root, "empty"), (link / "new", "symlink"),
                                   (home, "HOME"), (home / "new", "HOME")):
                with self.subTest(target=target):
                    result = subprocess.run(
                        [sys.executable, "-B", fixtures.__file__, "--work-dir", str(target),
                         "--fixture", "tiny-smoke", "--binary-dir", str(parent)],
                        env={**os.environ, "HOME": str(home)}, capture_output=True, timeout=5,
                    )
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(reason.encode(), result.stderr)
            self.assertEqual(list(home.iterdir()), [])
            self.assertEqual(list(escape.iterdir()), [])
            self.assertEqual(list(db_root.iterdir()), [db])
            self.assertEqual(db.read_bytes(), b"untouched")

    def test_v2_a01_counts(self):
        full = {
            "tiny": (10, 1_000), "standard": (200, 20_000), "large": (2_000, 1_000_000),
            "tool-heavy": (200, 20_000), "telemetry-heavy": (200, 100_000),
            "payload-heavy": (200, 4_000), "long-id": (200, 20_000),
        }
        self.assertEqual(
            {name: (fixtures.FIXTURES[name].sessions, fixtures.FIXTURES[name].observations)
             for name in full},
            full,
        )
        for name, count in (("tiny", 500), ("tool-heavy-smoke", 266), ("long-id-smoke", 259)):
            with self.subTest(name=name):
                profile = fixtures.FIXTURES[name]
                records = list(adapter_records(name, 35035, fixtures.SOURCE_IDS[0]))
                keys = [(record["event_id"], record["revision"]) for record in records]
                self.assertEqual(len(keys), count)
                self.assertEqual(len(set(keys)), count)
                facts = expected.adapter_facts(fixtures.source_config(profile, 35035))
                self.assertEqual(keys, [row[:2] for row in facts])
                if name == "tiny":
                    self.assertEqual(keys[256], (keys[255][0], 1))
                    self.assertEqual(records[0]["time_ns"], records[1]["time_ns"])
                    self.assertIn("worker_id", records[0]["identity"])
                elif name == "tool-heavy-smoke":
                    for start, result in zip(records[::2], records[1::2]):
                        self.assertEqual(start["identity"], result["identity"])
                        self.assertEqual(start["payload"]["result"], "started")
                        self.assertIn(result["payload"]["result"], ("failed", "succeeded"))
                else:
                    self.assertTrue(all(len(key) == 255 for key, _ in keys))
                    self.assertEqual(len({key[:-9] for key, _ in keys}), 1)

    def test_v2_a01_counts_negative_control(self):
        profile = fixtures.FIXTURES["tiny"]
        rows = list(expected.adapter_facts(fixtures.source_config(profile, 35035)))
        for corrupted in (rows[:256] + rows[257:], rows[:256] + [rows[255]] + rows[257:]):
            with self.assertRaisesRegex(ValueError, "event key mismatch"):
                list(fixtures.verify_facts(corrupted, rows))
