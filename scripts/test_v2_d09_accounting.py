import copy
import hashlib
import io
import json
import os
import sqlite3
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.dont_write_bytecode = True
SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import storage_v2_archive_accounting as accounting


CANDIDATE_SHA = "a" * 40
FIXTURE = "tool-heavy"
FIXTURE_DIGEST = hashlib.sha256(b"d09-tool-heavy-fixture-v1").hexdigest()


def _payload(index, size):
    seed = hashlib.sha256(f"d09-payload-{index}".encode()).digest()
    return (seed * ((size // len(seed)) + 2))[:size]


def _build_store(
    path,
    arm,
    *,
    baseline_rows=240,
    baseline_payload=2048,
    locator_rows=160,
    blocks=8,
    block_size=768,
    free_rows=40,
    free_size=1024,
    missing_index=None,
):
    connection = sqlite3.connect(str(path), isolation_level=None)
    connection.execute("PRAGMA page_size=4096")
    connection.execute("PRAGMA journal_mode=WAL")
    connection.execute("PRAGMA synchronous=FULL")
    connection.execute("PRAGMA foreign_keys=ON")
    connection.execute("PRAGMA secure_delete=ON")
    connection.execute(
        "CREATE TABLE agenturm_store_meta(key TEXT PRIMARY KEY, value TEXT NOT NULL)"
    )
    for key, value in (
        ("fixture", FIXTURE),
        ("fixture_digest", FIXTURE_DIGEST),
        ("logical_digest", hashlib.sha256(b"d09-logical").hexdigest()),
        ("page_digest", hashlib.sha256(b"d09-pages").hexdigest()),
    ):
        connection.execute(
            "INSERT INTO agenturm_store_meta(key, value) VALUES (?, ?)",
            (key, value),
        )

    if arm == "baseline":
        connection.execute(
            "CREATE TABLE agenturm_observations("
            "id INTEGER PRIMARY KEY, session_id TEXT, "
            "observed_at_unix_ns INTEGER, payload BLOB NOT NULL)"
        )
        connection.execute(
            "CREATE INDEX agenturm_observations_by_session "
            "ON agenturm_observations(session_id)"
        )
        connection.execute(
            "CREATE INDEX agenturm_observations_by_time "
            "ON agenturm_observations(observed_at_unix_ns)"
        )
        connection.execute("BEGIN")
        for index in range(baseline_rows):
            connection.execute(
                "INSERT INTO agenturm_observations"
                "(session_id, observed_at_unix_ns, payload) VALUES (?, ?, ?)",
                (
                    f"session-{index % 10}",
                    index * 1000,
                    _payload(index, baseline_payload),
                ),
            )
        connection.execute("COMMIT")

    elif arm == "archive":
        unique_clause = (
            ", UNIQUE(block_id, record_ordinal)" if missing_index != "slot" else ""
        )
        connection.execute(
            "CREATE TABLE agenturm_v4_observation_locators("
            "source_key INTEGER NOT NULL, session_id TEXT, "
            "event_id TEXT NOT NULL COLLATE BINARY, revision INTEGER NOT NULL, "
            "history_sequence INTEGER NOT NULL, "
            "observed_at_unix_ns INTEGER NOT NULL, "
            "state TEXT NOT NULL COLLATE BINARY "
            "CHECK(state IN ('hot', 'archive', 'retired')), "
            "block_id INTEGER, record_ordinal INTEGER, "
            "PRIMARY KEY(source_key, event_id, revision)"
            f"{unique_clause}) WITHOUT ROWID"
        )
        if missing_index != "sequence":
            connection.execute(
                "CREATE INDEX agenturm_v4_observation_locators_by_sequence "
                "ON agenturm_v4_observation_locators(history_sequence)"
            )
        if missing_index != "owner_time":
            connection.execute(
                "CREATE INDEX agenturm_v5_active_locators_by_owner_time "
                "ON agenturm_v4_observation_locators("
                "source_key, session_id, observed_at_unix_ns DESC, "
                "event_id COLLATE BINARY DESC, revision DESC) "
                "WHERE state IN ('hot', 'archive')"
            )
        connection.execute(
            "CREATE TABLE agenturm_evidence_blocks("
            "block_id INTEGER PRIMARY KEY AUTOINCREMENT, "
            "source_id TEXT NOT NULL, frame BLOB NOT NULL)"
        )
        connection.execute(
            "CREATE INDEX agenturm_evidence_blocks_by_owner "
            "ON agenturm_evidence_blocks(source_id, block_id)"
        )
        connection.execute(
            "CREATE TABLE agenturm_v3_replay_blocks("
            "block_id INTEGER PRIMARY KEY, payload BLOB NOT NULL)"
        )
        connection.execute(
            "CREATE TABLE agenturm_v3_replay_manifest("
            "id INTEGER PRIMARY KEY, state TEXT NOT NULL)"
        )
        connection.execute("BEGIN")
        for index in range(blocks):
            connection.execute(
                "INSERT INTO agenturm_evidence_blocks(source_id, frame) "
                "VALUES (?, ?)",
                (f"source-{index % 4}", _payload(1000 + index, block_size)),
            )
        for index in range(locator_rows):
            connection.execute(
                "INSERT INTO agenturm_v4_observation_locators("
                "source_key, session_id, event_id, revision, history_sequence, "
                "observed_at_unix_ns, state, block_id, record_ordinal) "
                "VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                (
                    1,
                    f"session-{index % 10}",
                    f"event-{index:05d}",
                    1,
                    index + 1,
                    index * 1000,
                    "archive",
                    index // 20 + 1,
                    index % 20,
                ),
            )
        for index in range(4):
            connection.execute(
                "INSERT INTO agenturm_v3_replay_blocks VALUES (?, ?)",
                (index, b"replay" * 10),
            )
        connection.execute(
            "INSERT INTO agenturm_v3_replay_manifest VALUES (1, 'sealed')"
        )
        connection.execute("COMMIT")
    else:
        raise ValueError(f"unknown arm: {arm}")

    if free_rows:
        connection.execute("CREATE TABLE scratch(payload BLOB NOT NULL)")
        connection.execute("BEGIN")
        for index in range(free_rows):
            connection.execute(
                "INSERT INTO scratch VALUES (?)",
                (_payload(5000 + index, free_size),),
            )
        connection.execute("COMMIT")
        connection.execute("DELETE FROM scratch")
        connection.execute("DROP TABLE scratch")

    connection.execute("PRAGMA wal_checkpoint(TRUNCATE)")
    connection.close()


class ArchiveAccountingTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.root = Path(self.temporary.name)
        self.workroot = self.root / "work"
        self.workroot.mkdir()

    def tearDown(self):
        self.temporary.cleanup()

    # ---- fixture helpers -------------------------------------------------

    def _archive_layout(
        self,
        name="archive",
        *,
        free_rows=40,
        missing_index=None,
    ):
        layout = self.root / name
        layout.mkdir(parents=True, exist_ok=False)
        _build_store(
            layout / "history.sqlite",
            "archive",
            free_rows=free_rows,
            missing_index=missing_index,
        )
        return layout

    def _baseline_layout(self, name="baseline", *, free_rows=0):
        layout = self.root / name
        layout.mkdir(parents=True, exist_ok=False)
        _build_store(
            layout / "history.sqlite",
            "baseline",
            free_rows=free_rows,
        )
        return layout

    def _builders(
        self,
        *,
        archive_free_rows=40,
        baseline_free_rows=0,
        missing_index=None,
    ):
        def baseline_builder(layout):
            _build_store(
                layout / "history.sqlite",
                "baseline",
                free_rows=baseline_free_rows,
            )

        def archive_builder(layout):
            _build_store(
                layout / "history.sqlite",
                "archive",
                free_rows=archive_free_rows,
                missing_index=missing_index,
            )

        return {"baseline": baseline_builder, "archive": archive_builder}

    def _green_report(self):
        report = accounting.build_accounting_evidence(
            self._builders(),
            root=self.root / "evidence",
            candidate_sha=CANDIDATE_SHA,
            fixture=FIXTURE,
            fixture_digest=FIXTURE_DIGEST,
        )
        return report

    def _measure_archive(self, layout, *, fixture_digest=FIXTURE_DIGEST):
        return accounting.measure_database_layout(
            layout,
            self.workroot,
            candidate_sha=CANDIDATE_SHA,
            fixture=FIXTURE,
            fixture_digest=fixture_digest,
            arm="archive",
        )

    # ---- allocation ------------------------------------------------------

    def test_v2_d09_allocation(self):
        layout = self._archive_layout("inventory")
        sidecar_bytes = {
            "history.sqlite-wal": b"",
            "history.sqlite-shm": b"s" * 512,
            "history.sqlite-journal": b"j" * 100,
            "history.workspace.sqlite": b"w" * 300,
        }
        for name, content in sidecar_bytes.items():
            (layout / name).write_bytes(content)
        inventory = accounting.inventory_layout(layout)
        self.assertEqual(inventory["status"], "ok")
        self.assertTrue(inventory["included_once"])
        self.assertFalse(inventory["double_counted"])

        paths = [item["path"] for item in inventory["files"]]
        self.assertEqual(len(paths), len(set(paths)))
        self.assertEqual(
            set(paths),
            {"history.sqlite"} | set(sidecar_bytes),
        )
        for item in inventory["files"]:
            stat_result = os.stat(layout / item["path"])
            self.assertEqual(item["raw_bytes"], stat_result.st_size)
            self.assertEqual(
                item["allocated_bytes"], stat_result.st_blocks * 512
            )
            self.assertEqual(item["sha256"], hashlib.sha256(
                (layout / item["path"]).read_bytes()
            ).hexdigest())
            self.assertIn("raw_bytes", item)
            self.assertIn("allocated_bytes", item)
        self.assertEqual(
            inventory["raw_bytes"],
            sum(item["raw_bytes"] for item in inventory["files"]),
        )
        self.assertEqual(
            inventory["allocated_bytes"],
            sum(item["allocated_bytes"] for item in inventory["files"]),
        )
        self.assertEqual(
            sum(role["raw_bytes"] for role in inventory["roles"].values()),
            inventory["raw_bytes"],
        )
        self.assertEqual(
            sum(role["allocated_bytes"] for role in inventory["roles"].values()),
            inventory["allocated_bytes"],
        )
        self.assertEqual(
            inventory["sidecars"],
            sorted(sidecar_bytes),
        )
        self.assertNotIn("history.sqlite", inventory["sidecars"])
        self.assertEqual(inventory["main"]["path"], "history.sqlite")
        self.assertEqual(inventory["main"]["role"], "main")
        by_path = {item["path"]: item for item in inventory["files"]}
        self.assertEqual(by_path["history.sqlite-wal"]["role"], "wal")
        self.assertEqual(by_path["history.sqlite-shm"]["role"], "shm")
        self.assertEqual(by_path["history.sqlite-journal"]["role"], "journal")
        self.assertEqual(by_path["history.workspace.sqlite"]["role"], "sidecar")

    def test_v2_d09_allocation_distinguishes_one_page_raw_allocation(self):
        layout = self.root / "sparse"
        layout.mkdir()
        database = layout / "history.sqlite"
        with open(database, "wb") as stream:
            stream.write(b"x" * 8192)
        os.truncate(database, 12288)
        inventory = accounting.inventory_layout(layout)
        main = inventory["main"]
        self.assertEqual(main["raw_bytes"], 12288)
        self.assertEqual(main["allocated_bytes"], 8192)
        self.assertEqual(
            main["allocated_bytes"], os.stat(database).st_blocks * 512
        )
        self.assertEqual(main["raw_bytes"] - main["allocated_bytes"], 4096)
        self.assertEqual(inventory["raw_bytes"], 12288)
        self.assertEqual(inventory["allocated_bytes"], 8192)

    def test_v2_d09_allocation_binds_facts_and_never_writes_source(self):
        layout = self._archive_layout("binding")
        before = accounting.inventory_layout(layout)
        measure = self._measure_archive(layout)
        after = accounting.inventory_layout(layout)
        self.assertEqual(after["files"], before["files"])
        self.assertEqual(after["raw_bytes"], before["raw_bytes"])
        self.assertEqual(after["allocated_bytes"], before["allocated_bytes"])

        facts = measure["facts"]
        self.assertTrue(facts["source_unchanged"])
        self.assertEqual(facts["writable_source_opens"], 0)
        self.assertTrue(facts["inspection_copy_used"])
        self.assertEqual(facts["integrity"], "ok")
        self.assertEqual(
            facts["source_hashes"],
            {
                entry["path"]: entry["sha256"]
                for entry in accounting.inventory_layout(layout)["files"]
            },
        )
        self.assertEqual(
            facts["source_hashes"]["history.sqlite"],
            accounting.inventory_layout(layout)["main"]["sha256"],
        )

        binding = measure["binding"]
        self.assertEqual(binding["candidate_sha"], CANDIDATE_SHA)
        self.assertEqual(binding["fixture"], FIXTURE)
        self.assertEqual(binding["fixture_digest"], FIXTURE_DIGEST)
        self.assertEqual(binding["page_size"], 4096)
        self.assertEqual(binding["journal_mode"], "wal")
        self.assertEqual(binding["sqlite_version"], sqlite3.sqlite_version)
        self.assertEqual(binding["meta_fixture_digest"], FIXTURE_DIGEST)
        self.assertTrue(binding["meta_matches_fixture_digest"])
        self.assertEqual(accounting.validate_binding(binding), [])
        self.assertEqual(
            accounting.validate_binding(binding, expected=binding), []
        )

        for key, value in (
            ("candidate_sha", "b" * 40),
            ("fixture_digest", "0" * 64),
            ("page_size", 8192),
            ("journal_mode", "delete"),
            ("sqlite_version", "0.0.0"),
        ):
            with self.subTest(key=key):
                bad = copy.deepcopy(binding)
                bad[key] = value
                self.assertTrue(
                    accounting.validate_binding(bad, expected=binding)
                )
        for key in (
            "candidate_sha",
            "fixture_digest",
            "page_size",
            "journal_mode",
            "sqlite_version",
        ):
            with self.subTest(missing=key):
                bad = copy.deepcopy(binding)
                del bad[key]
                self.assertTrue(
                    accounting.validate_binding(bad, expected=binding)
                )
        with self.subTest(format="candidate_sha"):
            bad = copy.deepcopy(binding)
            bad["candidate_sha"] = "not-a-sha"
            self.assertTrue(accounting.validate_binding(bad))

        wrong = self._measure_archive(layout, fixture_digest="f" * 64)
        self.assertFalse(wrong["binding"]["meta_matches_fixture_digest"])
        self.assertTrue(accounting.validate_binding(wrong["binding"]))

    # ---- indexes and reconciliation -------------------------------------

    def test_v2_d09_indexes(self):
        layout = self._archive_layout("indexes")
        measure = self._measure_archive(layout)
        attribution = measure["attribution"]
        reconciliation = measure["reconciliation"]
        self.assertTrue(attribution["dbstat_available"])
        self.assertEqual(attribution["status"], "OK")
        self.assertFalse(attribution["missing_dbstat"])
        self.assertEqual(attribution["unknown_ownership"], [])
        self.assertEqual(attribution["duplicate_objects"], [])
        self.assertEqual(attribution["missing_locator_indexes"], [])

        group = attribution["groups"][accounting.LOCATOR_TABLE]
        objects = {item["name"]: item for item in group["objects"]}
        self.assertEqual(
            set(objects),
            {
                accounting.LOCATOR_TABLE,
                accounting.OWNER_TIME_INDEX,
                accounting.SLOT_UNIQUENESS_INDEX,
                accounting.SEQUENCE_INDEX,
            },
        )
        for item in objects.values():
            self.assertEqual(item["tbl_name"], accounting.LOCATOR_TABLE)
        self.assertEqual(objects[accounting.LOCATOR_TABLE]["type"], "table")
        for index_name in (
            accounting.OWNER_TIME_INDEX,
            accounting.SLOT_UNIQUENESS_INDEX,
            accounting.SEQUENCE_INDEX,
        ):
            self.assertEqual(objects[index_name]["type"], "index")
            self.assertGreater(objects[index_name]["bytes"], 0)
            self.assertGreater(objects[index_name]["pages"], 0)

        locator_indexes = attribution["locator_indexes"]
        for key, index_name in (
            ("owner_time", accounting.OWNER_TIME_INDEX),
            ("slot_uniqueness", accounting.SLOT_UNIQUENESS_INDEX),
            ("sequence", accounting.SEQUENCE_INDEX),
        ):
            self.assertTrue(locator_indexes[key]["present"])
            self.assertTrue(locator_indexes[key]["attributed_to_locator"])
            self.assertEqual(locator_indexes[key]["name"], index_name)
            self.assertEqual(
                locator_indexes[key]["bytes"], objects[index_name]["bytes"]
            )
        self.assertEqual(
            locator_indexes["slot_uniqueness"]["origin"], "u"
        )

        table_bytes = objects[accounting.LOCATOR_TABLE]["bytes"]
        sequence_bytes = objects[accounting.SEQUENCE_INDEX]["bytes"]
        owner_bytes = objects[accounting.OWNER_TIME_INDEX]["bytes"]
        slot_bytes = objects[accounting.SLOT_UNIQUENESS_INDEX]["bytes"]
        locator = attribution["components"]["locator"]
        self.assertEqual(
            locator["bytes"], table_bytes + sequence_bytes + owner_bytes + slot_bytes
        )
        self.assertEqual(
            locator["bytes"] - (table_bytes + sequence_bytes),
            owner_bytes + slot_bytes,
        )
        self.assertFalse(locator["included_in_physical_total"])
        self.assertTrue(attribution["components"]["replay"]["present"])
        self.assertGreater(attribution["components"]["replay"]["bytes"], 0)
        self.assertTrue(attribution["components"]["blob"]["present"])
        self.assertGreater(attribution["components"]["blob"]["bytes"], 0)

        self.assertTrue(reconciliation["reconciled"])
        self.assertEqual(reconciliation["status"], "OK")
        self.assertGreater(reconciliation["freelist_pages"], 0)
        self.assertEqual(
            reconciliation["page_count"],
            reconciliation["live_pages"]
            + reconciliation["freelist_pages"]
            + reconciliation["structural_overhead_pages"],
        )
        self.assertEqual(
            reconciliation["main_raw_bytes"],
            reconciliation["live_bytes"]
            + reconciliation["freelist_bytes"]
            + reconciliation["structural_overhead_bytes"],
        )
        self.assertEqual(
            reconciliation["freelist_pages"], measure["facts"]["freelist_count"]
        )
        self.assertGreaterEqual(reconciliation["sqlite_internal_live_pages"], 2)
        self.assertFalse(reconciliation["freelist_is_disk_savings"])
        physical = reconciliation["physical"]
        self.assertEqual(
            physical["layout_raw_bytes"], measure["inventory"]["raw_bytes"]
        )
        self.assertEqual(
            physical["layout_allocated_bytes"],
            measure["inventory"]["allocated_bytes"],
        )
        self.assertEqual(
            physical["layout_allocated_bytes"],
            sum(
                item["allocated_bytes"]
                for item in measure["inventory"]["files"]
            ),
        )
        self.assertTrue(physical["included_once"])
        self.assertFalse(physical["double_counted"])
        self.assertFalse(physical["logical_components_added_to_physical_total"])
        self.assertFalse(physical["components_added_to_physical_total"])
        self.assertFalse(physical["logical_pages_added_to_physical_total"])
        self.assertFalse(physical["freelist_subtracted_from_physical_total"])

    def test_v2_d09_indexes_missing_dbstat_unknown_and_duplicates_fail(self):
        layout = self._archive_layout("index-check")
        facts = accounting.inspect_database_readonly(layout, self.workroot)
        inventory = accounting.inventory_layout(layout)

        missing = accounting.group_dbstat(
            facts["schema"],
            None,
            dbstat_available=False,
            dbstat_reason="no such table: dbstat",
            index_list_locators=facts["index_list_locators"],
            arm="archive",
        )
        self.assertFalse(missing["dbstat_available"])
        self.assertTrue(missing["missing_dbstat"])
        self.assertEqual(missing["status"], "INCOMPLETE")
        self.assertTrue(
            any("dbstat" in failure.lower() for failure in missing["failures"])
        )
        missing_reconciliation = accounting.reconcile_database(
            facts, inventory, missing, arm="archive"
        )
        self.assertFalse(missing_reconciliation["reconciled"])
        self.assertEqual(missing_reconciliation["status"], "INCOMPLETE")

        unknown_row = {
            "name": "mystery_orphan_index",
            "pages": 2,
            "bytes": 8192,
        }
        unknown = accounting.group_dbstat(
            facts["schema"],
            list(facts["dbstat"]["rows"]) + [unknown_row],
            index_list_locators=facts["index_list_locators"],
            arm="archive",
        )
        self.assertEqual(unknown["status"], "FAIL")
        self.assertEqual(
            [item["name"] for item in unknown["unknown_ownership"]],
            ["mystery_orphan_index"],
        )
        self.assertEqual(unknown["unknown_ownership"][0]["bytes"], 8192)
        self.assertNotIn(
            "sqlite_schema",
            [item["name"] for item in unknown["unknown_ownership"]],
        )
        self.assertTrue(
            any("unknown" in failure.lower() for failure in unknown["failures"])
        )

        duplicate_rows = list(facts["dbstat"]["rows"])
        duplicate_rows.append(dict(duplicate_rows[0]))
        duplicated = accounting.group_dbstat(
            facts["schema"],
            duplicate_rows,
            index_list_locators=facts["index_list_locators"],
            arm="archive",
        )
        self.assertEqual(duplicated["status"], "FAIL")
        self.assertEqual(
            duplicated["duplicate_objects"], [duplicate_rows[0]["name"]]
        )
        duplicated_reconciliation = accounting.reconcile_database(
            facts, inventory, duplicated, arm="archive"
        )
        self.assertFalse(duplicated_reconciliation["reconciled"])
        self.assertEqual(duplicated_reconciliation["status"], "FAIL")

        for missing_key, missing_name in (
            ("owner_time", accounting.OWNER_TIME_INDEX),
            ("slot", accounting.SLOT_UNIQUENESS_INDEX),
            ("sequence", accounting.SEQUENCE_INDEX),
        ):
            with self.subTest(missing_index=missing_key):
                variant = self._archive_layout(
                    f"missing-{missing_key}", missing_index=missing_key
                )
                result = self._measure_archive(variant)
                self.assertEqual(result["attribution"]["status"], "FAIL")
                self.assertIn(
                    missing_name,
                    result["attribution"]["missing_locator_indexes"],
                )
                self.assertFalse(
                    result["reconciliation"]["reconciled"]
                )
                self.assertEqual(result["reconciliation"]["status"], "FAIL")

    # ---- reclamation and lifecycle --------------------------------------

    def test_v2_d09_reclaim(self):
        layout = self._archive_layout("reclaim", free_rows=80)
        source_before = accounting.inventory_layout(layout)
        measure = self._measure_archive(layout)
        reconciliation = measure["reconciliation"]
        free_pages = measure["facts"]["freelist_count"]
        self.assertGreater(free_pages, 0)
        self.assertEqual(reconciliation["freelist_pages"], free_pages)
        self.assertGreater(reconciliation["freelist_bytes"], 0)
        self.assertEqual(
            reconciliation["physical"]["layout_allocated_bytes"],
            source_before["allocated_bytes"],
        )
        self.assertFalse(reconciliation["freelist_is_disk_savings"])
        self.assertFalse(
            reconciliation["physical"]["freelist_subtracted_from_physical_total"]
        )

        evidence_path = self.root / "reclaim-evidence.json"
        result = accounting.vacuum_into_copy(
            layout,
            self.workroot,
            evidence_path=evidence_path,
        )
        self.assertEqual(result["status"], "COMPLETE")
        self.assertTrue(result["complete"])
        self.assertIsNone(result["interruption"])
        self.assertEqual(result["vacuum_connection_target"], "disposable_copy")
        self.assertEqual(result["source_writable_opens"], 0)
        self.assertTrue(result["source_hashes_unchanged"])
        self.assertTrue(result["source_inventory_unchanged"])
        self.assertFalse(result["free_pages_are_disk_savings"])
        self.assertTrue(result["sqlite_temp_store_redirected"])
        self.assertEqual(
            Path(result["sqlite_temp_directory"]),
            Path(result["workspace"]) / "sqlite-temp",
        )
        self.assertEqual(result["vacuumed"]["freelist_pages"], 0)
        self.assertEqual(result["vacuumed"]["journal_mode"], "delete")
        self.assertTrue(result["integrity"]["passed"])
        self.assertEqual(result["integrity"]["input"], "ok")
        self.assertEqual(result["integrity"]["vacuumed"], "ok")
        self.assertTrue(result["a03_public_parity"]["passed"])
        self.assertEqual(
            result["a03_public_parity"]["input_digest"],
            result["a03_public_parity"]["vacuumed_digest"],
        )
        self.assertEqual(
            result["a03_public_parity"]["input_row_counts"],
            result["a03_public_parity"]["vacuumed_row_counts"],
        )
        self.assertEqual(
            result["vacuumed"]["meta_fixture_digest"], FIXTURE_DIGEST
        )
        self.assertGreater(result["reclaimed"]["raw_bytes"], 0)
        self.assertGreater(result["reclaimed"]["allocated_bytes"], 0)
        self.assertEqual(
            result["reclaimed"]["raw_bytes"],
            result["input"]["main_raw_bytes"] - result["vacuumed"]["raw_bytes"],
        )
        self.assertGreaterEqual(
            result["reclaimed"]["raw_bytes"],
            result["input"]["freelist_pages"] * result["input"]["page_size"],
        )
        self.assertEqual(
            result["reclaimed"]["allocated_bytes"],
            result["input"]["main_allocated_bytes"]
            - result["vacuumed"]["allocated_bytes"],
        )
        self.assertEqual(result["reclaimed"]["free_pages_removed"], free_pages)
        self.assertGreater(result["elapsed_ms"], 0.0)
        self.assertGreaterEqual(result["peak_temporary_disk_bytes"], 0)
        self.assertGreaterEqual(
            result["peak_temporary_disk_bytes"],
            result["vacuumed"]["raw_bytes"],
        )
        self.assertIsInstance(result["free_space_before_bytes"], int)
        self.assertIsInstance(result["free_space_after_bytes"], int)
        self.assertGreaterEqual(result["free_space_before_bytes"], 0)
        self.assertGreaterEqual(result["free_space_after_bytes"], 0)
        self.assertTrue(result["temporary_disk_samples"])
        self.assertFalse(result["workspace_preserved"])
        self.assertFalse(Path(result["workspace"]).exists())
        self.assertTrue(evidence_path.exists())
        persisted = json.loads(evidence_path.read_text())
        self.assertEqual(persisted["status"], "COMPLETE")
        self.assertEqual(persisted["schema"], accounting.RECLAMATION_SCHEMA)

        source_after = accounting.inventory_layout(layout)
        self.assertEqual(source_after["files"], source_before["files"])
        self.assertEqual(source_after["raw_bytes"], source_before["raw_bytes"])
        self.assertEqual(
            source_after["allocated_bytes"], source_before["allocated_bytes"]
        )

    def test_v2_d09_reclaim_compares_sealed_checkpoint_rebuilt_pairs(self):
        report = self._green_report()
        self.assertEqual(report["schema"], accounting.SCHEMA)
        self.assertEqual(
            set(report["stages"]), {"sealed", "post_checkpoint", "rebuilt"}
        )
        self.assertEqual(
            set(report["stages"]["sealed"]), {"baseline", "archive"}
        )
        lifecycle = report["lifecycle"]
        self.assertTrue(lifecycle["supported"])
        self.assertFalse(lifecycle["hand_vacuumed"])
        self.assertFalse(lifecycle["cherry_picked"])
        self.assertEqual(
            lifecycle["stages"], ["sealed", "post_checkpoint", "rebuilt"]
        )
        for arm in ("baseline", "archive"):
            arm_lifecycle = lifecycle["arms"][arm]
            self.assertTrue(arm_lifecycle["identical"])
            self.assertEqual(
                arm_lifecycle["sealed_main_sha256"],
                arm_lifecycle["post_checkpoint_main_sha256"],
            )
            self.assertEqual(
                arm_lifecycle["sealed_main_sha256"],
                arm_lifecycle["rebuilt_main_sha256"],
            )
            for stage in ("sealed", "post_checkpoint", "rebuilt"):
                entry = report["stages"][stage][arm]
                self.assertEqual(entry["reclamation"]["status"], "COMPLETE")
                self.assertTrue(entry["reclamation"]["complete"])
                self.assertTrue(entry["reclamation"]["integrity"]["passed"])
                self.assertTrue(
                    entry["reclamation"]["a03_public_parity"]["passed"]
                )
                self.assertTrue(entry["reconciliation"]["reconciled"])
                self.assertEqual(entry["binding"]["candidate_sha"], CANDIDATE_SHA)
                self.assertEqual(
                    entry["binding"]["fixture_digest"], FIXTURE_DIGEST
                )
                self.assertEqual(entry["binding"]["page_size"], 4096)
                self.assertEqual(entry["binding"]["journal_mode"], "wal")
                self.assertEqual(
                    entry["binding"]["sqlite_version"], sqlite3.sqlite_version
                )
        self.assertTrue(report["stage_comparison"]["all_identical"])
        self.assertTrue(report["lifecycle"]["paired_fixture_identical"])
        self.assertEqual(report["binding"]["candidate_sha"], CANDIDATE_SHA)
        self.assertEqual(report["binding"]["fixture_digest"], FIXTURE_DIGEST)
        self.assertIn("D12U", report["reusable_evidence_fields"])
        self.assertIn("D12T", report["reusable_evidence_fields"])
        self.assertIn("D14", report["reusable_evidence_fields"])
        for field in (
            "binding",
            "inventory",
            "attribution",
            "reconciliation",
            "reclamation",
        ):
            for target in ("D12U", "D12T", "D14"):
                self.assertIn(field, report["reusable_evidence_fields"][target])

        gate = report["gate"]
        self.assertEqual(gate["status"], "PASS")
        self.assertEqual(
            {name: check["status"] for name, check in gate["checks"].items()},
            {
                "v2_d09_binding": "PASS",
                "v2_d09_inventory": "PASS",
                "v2_d09_indexes": "PASS",
                "v2_d09_lifecycle": "PASS",
                "v2_d09_reclamation": "PASS",
                "v2_d09_physical": "PASS",
            },
        )
        self.assertLessEqual(
            gate["checks"]["v2_d09_physical"]["archive_baseline_ratio"],
            accounting.D08_SIZE_NUMERATOR / accounting.D08_SIZE_DENOMINATOR,
        )

    def test_v2_d09_reclaim_red_control_fails_physical_gate_with_free_pages(self):
        report = accounting.build_accounting_evidence(
            self._builders(archive_free_rows=1100),
            root=self.root / "red-evidence",
            candidate_sha=CANDIDATE_SHA,
            fixture=FIXTURE,
            fixture_digest=FIXTURE_DIGEST,
        )
        gate = report["gate"]
        physical = gate["checks"]["v2_d09_physical"]
        self.assertEqual(physical["status"], "FAIL")
        self.assertGreater(physical["archive_baseline_ratio"], 1.0)
        self.assertFalse(physical["passed"])
        self.assertEqual(gate["status"], "FAIL")
        archive = report["stages"]["sealed"]["archive"]
        self.assertGreater(archive["reconciliation"]["freelist_pages"], 0)
        self.assertGreater(archive["reclamation"]["reclaimed"]["raw_bytes"], 0)
        self.assertEqual(archive["reclamation"]["status"], "COMPLETE")

    def test_v2_d09_reclaim_gate_rejects_hand_vacuumed_cherry_picked_and_bad_evidence(self):
        report = self._green_report()
        root = self.root / "evidence"

        mutated = copy.deepcopy(report)
        mutated["lifecycle"]["hand_vacuumed"] = True
        gate = accounting.evaluate_accounting_evidence(
            mutated, artifact_root=root
        )
        self.assertEqual(gate["checks"]["v2_d09_lifecycle"]["status"], "FAIL")
        self.assertNotEqual(gate["status"], "PASS")

        mutated = copy.deepcopy(report)
        mutated["lifecycle"]["cherry_picked"] = True
        gate = accounting.evaluate_accounting_evidence(
            mutated, artifact_root=root
        )
        self.assertEqual(gate["checks"]["v2_d09_lifecycle"]["status"], "FAIL")
        self.assertNotEqual(gate["status"], "PASS")

        mutated = copy.deepcopy(report)
        mutated["lifecycle"].pop("supported")
        gate = accounting.evaluate_accounting_evidence(
            mutated, artifact_root=root
        )
        self.assertEqual(gate["checks"]["v2_d09_lifecycle"]["status"], "BLOCKED")
        self.assertEqual(gate["status"], "BLOCKED")

        mutated = copy.deepcopy(report)
        del mutated["stages"]["rebuilt"]
        gate = accounting.evaluate_accounting_evidence(
            mutated, artifact_root=root
        )
        self.assertEqual(gate["checks"]["v2_d09_lifecycle"]["status"], "BLOCKED")
        self.assertNotEqual(gate["status"], "PASS")

        mutated = copy.deepcopy(report)
        mutated["stages"]["sealed"]["archive"]["reclamation"]["status"] = "INCOMPLETE"
        mutated["stages"]["sealed"]["archive"]["reclamation"]["complete"] = False
        mutated["stages"]["sealed"]["archive"]["reclamation"]["interruption"] = {
            "kind": "cancelled",
            "phase": "during_vacuum",
        }
        gate = accounting.evaluate_accounting_evidence(
            mutated, artifact_root=root
        )
        self.assertEqual(
            gate["checks"]["v2_d09_reclamation"]["status"], "INCOMPLETE"
        )
        self.assertEqual(gate["status"], "INCOMPLETE")

        mutated = copy.deepcopy(report)
        mutated["stages"]["sealed"]["archive"]["attribution"][
            "locator_indexes"
        ]["owner_time"]["present"] = False
        mutated["stages"]["sealed"]["archive"]["attribution"][
            "locator_indexes"
        ]["owner_time"]["attributed_to_locator"] = False
        gate = accounting.evaluate_accounting_evidence(
            mutated, artifact_root=root
        )
        self.assertEqual(gate["checks"]["v2_d09_indexes"]["status"], "FAIL")
        self.assertNotEqual(gate["status"], "PASS")

        mutated = copy.deepcopy(report)
        mutated["stages"]["sealed"]["baseline"]["inventory"]["raw_bytes"] += 4096
        gate = accounting.evaluate_accounting_evidence(
            mutated, artifact_root=root
        )
        self.assertEqual(gate["checks"]["v2_d09_inventory"]["status"], "FAIL")
        self.assertNotEqual(gate["status"], "PASS")

        mutated = copy.deepcopy(report)
        mutated["binding"]["fixture_digest"] = "0" * 64
        gate = accounting.evaluate_accounting_evidence(
            mutated, artifact_root=root
        )
        self.assertEqual(gate["checks"]["v2_d09_binding"]["status"], "FAIL")
        self.assertNotEqual(gate["status"], "PASS")

    def test_v2_d09_reclaim_reports_whole_layout_with_sidecar_delta(self):
        layout = self._archive_layout("sidecar-reclaim", free_rows=80)
        sidecar = layout / "history.workspace.sqlite"
        sidecar_bytes = b"d09-sidecar-layout-bytes-" * 1024
        sidecar.write_bytes(sidecar_bytes)
        source_before = accounting.inventory_layout(layout)
        self.assertGreater(source_before["sidecar_raw_bytes"], 0)
        self.assertEqual(
            source_before["sidecar_raw_bytes"], len(sidecar_bytes)
        )

        result = accounting.vacuum_into_copy(layout, self.workroot)
        self.assertEqual(result["status"], "COMPLETE")
        self.assertTrue(result["complete"])
        reclaimed = result["reclaimed"]
        whole = reclaimed["whole_layout"]
        self.assertEqual(
            reclaimed["raw_bytes"],
            result["input"]["main_raw_bytes"]
            - result["vacuumed"]["raw_bytes"],
        )
        self.assertEqual(
            reclaimed["allocated_bytes"],
            result["input"]["main_allocated_bytes"]
            - result["vacuumed"]["allocated_bytes"],
        )
        self.assertEqual(
            whole["input_sidecar_raw_bytes"],
            source_before["sidecar_raw_bytes"],
        )
        self.assertEqual(
            whole["input_sidecar_allocated_bytes"],
            source_before["sidecar_allocated_bytes"],
        )
        self.assertEqual(whole["vacuumed_sidecar_raw_bytes"], 0)
        self.assertEqual(whole["vacuumed_sidecar_allocated_bytes"], 0)
        self.assertEqual(
            whole["reclaimed_sidecar_raw_bytes"],
            whole["input_sidecar_raw_bytes"],
        )
        self.assertEqual(
            whole["reclaimed_sidecar_allocated_bytes"],
            whole["input_sidecar_allocated_bytes"],
        )
        self.assertEqual(
            whole["input_raw_bytes"],
            result["input"]["main_raw_bytes"]
            + whole["input_sidecar_raw_bytes"],
        )
        self.assertEqual(
            whole["reclaimed_raw_bytes"],
            reclaimed["raw_bytes"] + whole["reclaimed_sidecar_raw_bytes"],
        )
        self.assertGreater(
            whole["reclaimed_raw_bytes"], reclaimed["raw_bytes"]
        )
        self.assertEqual(
            whole["reclaimed_allocated_bytes"],
            reclaimed["allocated_bytes"]
            + whole["reclaimed_sidecar_allocated_bytes"],
        )
        self.assertGreater(
            whole["reclaimed_allocated_bytes"],
            reclaimed["allocated_bytes"],
        )
        source_after = accounting.inventory_layout(layout)
        self.assertEqual(source_after["files"], source_before["files"])

    # ---- interruption ----------------------------------------------------

    def test_v2_d09_interruption(self):
        layout = self._archive_layout("interrupt-disk-full")
        before = accounting.inventory_layout(layout)
        evidence_path = self.root / "disk-full-evidence.json"
        result = accounting.vacuum_into_copy(
            layout,
            self.workroot,
            evidence_path=evidence_path,
            interruption_plan={"kind": "disk_full"},
            free_space_override=0,
        )
        self.assertEqual(result["status"], "INCOMPLETE")
        self.assertFalse(result["complete"])
        self.assertTrue(result["partial_evidence_preserved"])
        self.assertEqual(result["interruption"]["kind"], "disk_full")
        self.assertEqual(result["interruption"]["phase"], "free_space_preflight")
        self.assertEqual(result["free_space_before_bytes"], 0)
        self.assertTrue(result["source_hashes_unchanged"])
        self.assertTrue(result["source_inventory_unchanged"])
        self.assertEqual(result["source_writable_opens"], 0)
        self.assertIsNone(result["vacuumed"])
        self.assertFalse(result["integrity"]["passed"])
        self.assertFalse(result["sqlite_temp_store_redirected"])
        self.assertGreaterEqual(result["elapsed_ms"], 0.0)
        self.assertGreaterEqual(result["peak_temporary_disk_bytes"], 0)
        self.assertTrue(result["workspace_preserved"])
        self.assertTrue(Path(result["workspace"]).exists())
        self.assertTrue(evidence_path.exists())
        persisted = json.loads(evidence_path.read_text())
        self.assertEqual(persisted["status"], "INCOMPLETE")
        self.assertFalse(persisted["complete"])
        self.assertEqual(persisted["interruption"]["kind"], "disk_full")

        after = accounting.inventory_layout(layout)
        self.assertEqual(after["files"], before["files"])
        self.assertEqual(after["raw_bytes"], before["raw_bytes"])
        self.assertEqual(after["allocated_bytes"], before["allocated_bytes"])

    def test_v2_d09_interruption_cancellation_mid_vacuum_preserves_source(self):
        layout = self._archive_layout("interrupt-cancel")
        before = accounting.inventory_layout(layout)
        evidence_path = self.root / "cancel-evidence.json"
        result = accounting.vacuum_into_copy(
            layout,
            self.workroot,
            evidence_path=evidence_path,
            interruption_plan={
                "kind": "cancelled",
                "phase": "during_vacuum",
            },
        )
        self.assertEqual(result["status"], "INCOMPLETE")
        self.assertFalse(result["complete"])
        self.assertTrue(result["partial_evidence_preserved"])
        self.assertEqual(result["interruption"]["kind"], "cancelled")
        self.assertEqual(result["interruption"]["phase"], "during_vacuum")
        self.assertIn("interrupt", result["interruption"]["reason"].lower())
        self.assertTrue(result["source_hashes_unchanged"])
        self.assertTrue(result["source_inventory_unchanged"])
        self.assertEqual(result["source_writable_opens"], 0)
        self.assertIsNone(result["vacuumed"])
        self.assertFalse(result["integrity"]["passed"])
        self.assertTrue(result["sqlite_temp_store_redirected"])
        self.assertGreaterEqual(result["elapsed_ms"], 0.0)
        self.assertGreaterEqual(result["peak_temporary_disk_bytes"], 0)
        self.assertTrue(result["workspace_preserved"])
        self.assertTrue(Path(result["workspace"]).exists())
        self.assertTrue(evidence_path.exists())
        persisted = json.loads(evidence_path.read_text())
        self.assertEqual(persisted["status"], "INCOMPLETE")
        self.assertEqual(persisted["interruption"]["kind"], "cancelled")

        after = accounting.inventory_layout(layout)
        self.assertEqual(after["files"], before["files"])
        self.assertEqual(after["raw_bytes"], before["raw_bytes"])
        self.assertEqual(after["allocated_bytes"], before["allocated_bytes"])

    def test_v2_d09_vacuum_detects_source_change_during_run(self):
        layout = self._archive_layout("source-change-during-vacuum", free_rows=80)
        before = accounting.inventory_layout(layout)
        original_inspect = accounting._inspect_connection_copy
        inspected = []

        def inspect_then_mutate_source(database_path, layout_root, *, temp_directory=None):
            facts = original_inspect(
                database_path, layout_root, temp_directory=temp_directory
            )
            inspected.append(database_path)
            if len(inspected) == 1:
                (layout / "history.workspace.sqlite").write_bytes(
                    b"source-mutated-during-vacuum"
                )
            return facts

        evidence_path = self.root / "source-change-during-vacuum.json"
        with mock.patch.object(
            accounting,
            "_inspect_connection_copy",
            side_effect=inspect_then_mutate_source,
        ):
            result = accounting.vacuum_into_copy(
                layout,
                self.workroot,
                evidence_path=evidence_path,
                database="history.sqlite",
            )
        self.assertEqual(len(inspected), 2)
        self.assertEqual(result["status"], "INCOMPLETE")
        self.assertFalse(result["complete"])
        self.assertFalse(result["source_hashes_unchanged"])
        self.assertFalse(result["source_inventory_unchanged"])
        self.assertEqual(result["interruption"]["kind"], "validation")
        self.assertEqual(result["interruption"]["phase"], "measurement")
        self.assertTrue(result["integrity"]["passed"])
        self.assertTrue(result["a03_public_parity"]["passed"])
        self.assertTrue(result["workspace_preserved"])
        self.assertFalse(result["workspace_cleaned"])
        self.assertTrue(result["partial_evidence_preserved"])
        self.assertTrue(Path(result["workspace"]).exists())
        self.assertTrue(result["sqlite_temp_store_redirected"])
        self.assertGreater(
            result["source_inventory_after"]["sidecar_raw_bytes"], 0
        )
        self.assertGreater(
            result["source_inventory_after"]["sidecar_raw_bytes"],
            before["sidecar_raw_bytes"],
        )
        persisted = json.loads(evidence_path.read_text())
        self.assertEqual(persisted["status"], "INCOMPLETE")
        self.assertFalse(persisted["source_hashes_unchanged"])
        self.assertTrue(persisted["workspace_preserved"])
        self.assertFalse(persisted["workspace_cleaned"])
        self.assertTrue(persisted["partial_evidence_preserved"])
        self.assertTrue(Path(persisted["workspace"]).exists())
        after = accounting.inventory_layout(layout)
        self.assertTrue(
            after["files"]
            != before["files"]
        )

    def test_v2_d09_recover_preserved_workspace_after_interruption(self):
        layout = self._archive_layout("recover-interrupted")
        before = accounting.inventory_layout(layout)
        interrupted_path = self.root / "recover-interrupted.json"
        interrupted = accounting.vacuum_into_copy(
            layout,
            self.workroot,
            evidence_path=interrupted_path,
            interruption_plan={
                "kind": "cancelled",
                "phase": "during_vacuum",
            },
        )
        self.assertEqual(interrupted["status"], "INCOMPLETE")
        workspace = Path(interrupted["workspace"])
        self.assertTrue(workspace.exists())
        recovery_path = self.root / "recover-interrupted-recovery.json"

        recovery = accounting.recover_interrupted_reclamation(
            interrupted_path, self.workroot, evidence_path=recovery_path
        )
        self.assertEqual(recovery["schema"], accounting.RECOVERY_SCHEMA)
        self.assertEqual(recovery["status"], "RECOVERED")
        self.assertTrue(recovery["recovered"])
        self.assertEqual(
            recovery["interrupted_evidence"], str(interrupted_path)
        )
        self.assertEqual(recovery["interrupted_status"], "INCOMPLETE")
        self.assertEqual(
            recovery["interrupted_interruption"]["kind"], "cancelled"
        )
        self.assertTrue(recovery["workspace_validated"])
        self.assertTrue(recovery["source_unchanged_since_interruption"])
        self.assertTrue(recovery["restarted"])
        self.assertTrue(recovery["workspace_preserved_after_recovery"])
        self.assertTrue(workspace.exists())
        self.assertIn("input", recovery["workspace_sqlite_checks"])
        input_check = recovery["workspace_sqlite_checks"]["input"]
        self.assertEqual(input_check["integrity"], "ok")
        self.assertIsInstance(input_check["page_count"], int)
        self.assertTrue(input_check["public_digest"])
        self.assertEqual(
            recovery["reclamation"]["status"], "COMPLETE"
        )
        self.assertTrue(recovery["reclamation"]["complete"])
        self.assertIsNone(recovery["failure"])
        workspace_inventory = accounting.inventory_layout(workspace)
        fresh_reclamation = recovery["reclamation"]
        self.assertGreaterEqual(
            recovery["recovery_peak_temporary_disk_raw_bytes"],
            workspace_inventory["raw_bytes"]
            + fresh_reclamation["peak_temporary_disk_raw_bytes"],
        )
        self.assertGreaterEqual(
            recovery["recovery_peak_temporary_disk_allocated_bytes"],
            workspace_inventory["allocated_bytes"]
            + fresh_reclamation["peak_temporary_disk_allocated_bytes"],
        )
        self.assertEqual(
            recovery["recovery_peak_temporary_disk_bytes"],
            max(
                recovery["recovery_peak_temporary_disk_raw_bytes"],
                recovery["recovery_peak_temporary_disk_allocated_bytes"],
            ),
        )
        self.assertGreater(
            recovery["recovery_peak_temporary_disk_bytes"],
            fresh_reclamation["peak_temporary_disk_bytes"],
        )
        self.assertEqual(
            recovery["recovery_scope"],
            "preserved_workspace_validation_scratch_and_fresh_reclamation_workspace",
        )
        self.assertGreaterEqual(
            recovery["interruption_peak_temporary_disk_bytes"], 0
        )
        self.assertEqual(
            recovery["peak_temporary_disk_bytes"],
            max(
                recovery["interruption_peak_temporary_disk_bytes"],
                recovery["recovery_peak_temporary_disk_bytes"],
            ),
        )
        self.assertGreaterEqual(
            recovery["recovery_elapsed_ms"],
            recovery["reclamation"]["elapsed_ms"],
        )
        persisted_recovery = json.loads(recovery_path.read_text())
        self.assertEqual(persisted_recovery["status"], "RECOVERED")
        persisted_interrupted = json.loads(interrupted_path.read_text())
        self.assertEqual(persisted_interrupted["status"], "INCOMPLETE")
        self.assertFalse(persisted_interrupted["complete"])
        self.assertEqual(persisted_interrupted["workspace"], str(workspace))
        after = accounting.inventory_layout(layout)
        self.assertEqual(after["files"], before["files"])
        self.assertEqual(after["raw_bytes"], before["raw_bytes"])
        self.assertEqual(after["allocated_bytes"], before["allocated_bytes"])

    def test_v2_d09_recover_rejects_source_changed_since_interruption(self):
        layout = self._archive_layout("recover-changed-source")
        interrupted_path = self.root / "recover-changed-source.json"
        interrupted = accounting.vacuum_into_copy(
            layout,
            self.workroot,
            evidence_path=interrupted_path,
            interruption_plan={
                "kind": "cancelled",
                "phase": "during_vacuum",
            },
        )
        self.assertEqual(interrupted["status"], "INCOMPLETE")
        workspace = Path(interrupted["workspace"])
        (layout / "history.workspace.sqlite").write_bytes(
            b"changed-after-interruption"
        )
        recovery = accounting.recover_interrupted_reclamation(
            interrupted_path, self.workroot
        )
        self.assertEqual(recovery["status"], "INCOMPLETE")
        self.assertFalse(recovery["recovered"])
        self.assertFalse(recovery["source_unchanged_since_interruption"])
        self.assertTrue(recovery["workspace_validated"])
        self.assertFalse(recovery["restarted"])
        self.assertIsNone(recovery["reclamation"])
        self.assertEqual(
            recovery["failure"]["reason"],
            "source layout changed since the interrupted reclamation",
        )
        self.assertTrue(recovery["workspace_preserved_after_recovery"])
        self.assertTrue(workspace.exists())

    def test_v2_d09_recover_preserves_workspace_and_source_change_failure_reasons(
        self,
    ):
        layout = self._archive_layout("recover-both-failures")
        interrupted_path = self.root / "recover-both-failures.json"
        interrupted = accounting.vacuum_into_copy(
            layout,
            self.workroot,
            evidence_path=interrupted_path,
            interruption_plan={
                "kind": "cancelled",
                "phase": "during_vacuum",
            },
        )
        workspace = Path(interrupted["workspace"])
        (workspace / "input" / "history.sqlite").write_bytes(
            b"corrupted-preserved-workspace-input"
        )
        (layout / "history.workspace.sqlite").write_bytes(
            b"changed-after-interruption"
        )
        recovery = accounting.recover_interrupted_reclamation(
            interrupted_path, self.workroot
        )
        self.assertEqual(recovery["status"], "INCOMPLETE")
        self.assertFalse(recovery["recovered"])
        self.assertFalse(recovery["workspace_validated"])
        self.assertFalse(recovery["source_unchanged_since_interruption"])
        self.assertFalse(recovery["restarted"])
        self.assertIsNone(recovery["reclamation"])
        self.assertIn(
            "preserved workspace validation failed",
            recovery["workspace_validation_failure"],
        )
        self.assertEqual(
            recovery["source_change_failure"],
            "source layout changed since the interrupted reclamation",
        )
        reason = recovery["failure"]["reason"]
        self.assertIn("preserved workspace validation failed", reason)
        self.assertIn(
            "source layout changed since the interrupted reclamation",
            reason,
        )
        self.assertTrue(recovery["workspace_preserved_after_recovery"])
        self.assertTrue(workspace.exists())

    def test_v2_d09_gate_prefers_failure_over_incomplete_and_checks_incomplete_entries(self):
        report = self._green_report()
        root = self.root / "evidence"

        mutated = copy.deepcopy(report)
        incomplete = mutated["stages"]["sealed"]["archive"]["reclamation"]
        incomplete["status"] = "INCOMPLETE"
        incomplete["complete"] = False
        incomplete["interruption"] = {
            "kind": "cancelled",
            "phase": "during_vacuum",
        }
        mutated["stages"]["rebuilt"]["baseline"]["reclamation"][
            "source_writable_opens"
        ] = 1
        gate = accounting.evaluate_accounting_evidence(
            mutated, artifact_root=root
        )
        reclamation = gate["checks"]["v2_d09_reclamation"]
        self.assertEqual(reclamation["status"], "FAIL")
        self.assertTrue(
            any(
                "reports writable source opens" in failure
                for failure in reclamation["failures"]
            )
        )
        self.assertTrue(reclamation["incomplete_reasons"])
        self.assertEqual(gate["status"], "FAIL")

        mutated = copy.deepcopy(report)
        incomplete = mutated["stages"]["sealed"]["archive"]["reclamation"]
        incomplete["status"] = "INCOMPLETE"
        incomplete["complete"] = False
        incomplete["interruption"] = {
            "kind": "cancelled",
            "phase": "during_vacuum",
        }
        incomplete["source_writable_opens"] = 1
        gate = accounting.evaluate_accounting_evidence(
            mutated, artifact_root=root
        )
        reclamation = gate["checks"]["v2_d09_reclamation"]
        self.assertEqual(reclamation["status"], "FAIL")
        self.assertTrue(
            any(
                "sealed/archive reports writable source opens" in failure
                for failure in reclamation["failures"]
            )
        )
        self.assertEqual(gate["status"], "FAIL")

    def test_v2_d09_gate_rejects_validation_failures_in_incomplete_entries(self):
        report = self._green_report()
        root = self.root / "evidence"

        mutated = copy.deepcopy(report)
        incomplete = mutated["stages"]["sealed"]["archive"]["reclamation"]
        incomplete["status"] = "INCOMPLETE"
        incomplete["complete"] = False
        incomplete["interruption"] = {
            "kind": "validation",
            "phase": "measurement",
        }
        incomplete["workspace_preserved"] = True
        incomplete["workspace_cleaned"] = False
        incomplete["integrity"] = {
            "input": "ok",
            "vacuumed": "corrupt",
            "passed": False,
        }
        gate = accounting.evaluate_accounting_evidence(
            mutated, artifact_root=root
        )
        reclamation = gate["checks"]["v2_d09_reclamation"]
        self.assertEqual(reclamation["status"], "FAIL")
        self.assertTrue(
            any(
                "sealed/archive integrity check did not pass" in failure
                for failure in reclamation["failures"]
            )
        )

        mutated = copy.deepcopy(report)
        incomplete = mutated["stages"]["sealed"]["archive"]["reclamation"]
        incomplete["status"] = "INCOMPLETE"
        incomplete["complete"] = False
        incomplete["interruption"] = {
            "kind": "validation",
            "phase": "measurement",
        }
        incomplete["workspace_preserved"] = True
        incomplete["workspace_cleaned"] = False
        incomplete["a03_public_parity"]["passed"] = False
        incomplete["a03_public_parity"]["vacuumed_digest"] = "f" * 64
        gate = accounting.evaluate_accounting_evidence(
            mutated, artifact_root=root
        )
        reclamation = gate["checks"]["v2_d09_reclamation"]
        self.assertEqual(reclamation["status"], "FAIL")
        self.assertTrue(
            any(
                "sealed/archive A03 public parity did not pass" in failure
                for failure in reclamation["failures"]
            )
        )
        self.assertTrue(
            any(
                "sealed/archive A03 public digests differ" in failure
                for failure in reclamation["failures"]
            )
        )

        mutated = copy.deepcopy(report)
        incomplete = mutated["stages"]["sealed"]["archive"]["reclamation"]
        incomplete["status"] = "INCOMPLETE"
        incomplete["complete"] = False
        incomplete["interruption"] = {
            "kind": "validation",
            "phase": "measurement",
        }
        incomplete["workspace_preserved"] = True
        incomplete["workspace_cleaned"] = False
        incomplete["reclaimed"]["whole_layout"]["reclaimed_raw_bytes"] += 1
        gate = accounting.evaluate_accounting_evidence(
            mutated, artifact_root=root
        )
        reclamation = gate["checks"]["v2_d09_reclamation"]
        self.assertEqual(reclamation["status"], "FAIL")
        self.assertTrue(
            any(
                "sealed/archive whole-layout reclaimed raw disagrees" in failure
                for failure in reclamation["failures"]
            )
        )

        mutated = copy.deepcopy(report)
        incomplete = mutated["stages"]["sealed"]["archive"]["reclamation"]
        incomplete["status"] = "INCOMPLETE"
        incomplete["complete"] = False
        incomplete["interruption"] = {
            "kind": "cancelled",
            "phase": "before_copy",
        }
        incomplete["input"] = None
        incomplete["vacuumed"] = None
        incomplete["reclaimed"] = None
        incomplete["integrity"] = {
            "input": None,
            "vacuumed": None,
            "passed": False,
        }
        incomplete["a03_public_parity"] = {
            "passed": False,
            "input_digest": None,
            "vacuumed_digest": None,
        }
        incomplete["sqlite_temp_store_redirected"] = False
        incomplete["workspace_preserved"] = True
        incomplete["workspace_cleaned"] = False
        gate = accounting.evaluate_accounting_evidence(
            mutated, artifact_root=root
        )
        reclamation = gate["checks"]["v2_d09_reclamation"]
        self.assertEqual(reclamation["status"], "INCOMPLETE")
        self.assertEqual(reclamation.get("violations"), [])

    def test_v2_d09_gate_keeps_real_partial_interruption_incomplete(self):
        report = self._green_report()
        root = self.root / "evidence"

        for index, phase in enumerate(("before_vacuum", "during_vacuum")):
            with self.subTest(phase=phase):
                layout = self._archive_layout(f"gate-partial-{phase}-{index}")
                interrupted = accounting.vacuum_into_copy(
                    layout,
                    self.workroot,
                    interruption_plan={
                        "kind": "cancelled",
                        "phase": phase,
                    },
                )
                self.assertEqual(interrupted["status"], "INCOMPLETE")
                self.assertEqual(interrupted["integrity"]["input"], "ok")
                self.assertIsNone(interrupted["integrity"]["vacuumed"])
                self.assertFalse(interrupted["integrity"]["passed"])
                mutated = copy.deepcopy(report)
                mutated["stages"]["sealed"]["archive"][
                    "reclamation"
                ] = interrupted
                gate = accounting.evaluate_accounting_evidence(
                    mutated, artifact_root=root
                )
                reclamation = gate["checks"]["v2_d09_reclamation"]
                self.assertEqual(reclamation["status"], "INCOMPLETE")
                self.assertEqual(reclamation.get("violations"), [])
                self.assertEqual(gate["status"], "INCOMPLETE")

        mutated = copy.deepcopy(report)
        incomplete = mutated["stages"]["sealed"]["archive"]["reclamation"]
        incomplete["status"] = "INCOMPLETE"
        incomplete["complete"] = False
        incomplete["interruption"] = {
            "kind": "validation",
            "phase": "measurement",
        }
        incomplete["workspace_preserved"] = True
        incomplete["workspace_cleaned"] = False
        incomplete["integrity"] = {
            "input": "ok",
            "vacuumed": "corrupt",
            "passed": False,
        }
        gate = accounting.evaluate_accounting_evidence(
            mutated, artifact_root=root
        )
        reclamation = gate["checks"]["v2_d09_reclamation"]
        self.assertEqual(reclamation["status"], "FAIL")
        self.assertTrue(
            any(
                "sealed/archive integrity check did not pass" in failure
                for failure in reclamation["failures"]
            )
        )
        self.assertEqual(gate["status"], "FAIL")

    def test_v2_d09_gate_requires_sqlite_temp_store_redirect_on_complete_entries(
        self,
    ):
        report = self._green_report()
        root = self.root / "evidence"
        mutated = copy.deepcopy(report)
        mutated["stages"]["sealed"]["archive"]["reclamation"][
            "sqlite_temp_store_redirected"
        ] = False
        gate = accounting.evaluate_accounting_evidence(
            mutated, artifact_root=root
        )
        reclamation = gate["checks"]["v2_d09_reclamation"]
        self.assertEqual(reclamation["status"], "FAIL")
        self.assertTrue(
            any(
                "SQLite temp store was not redirected" in failure
                for failure in reclamation["failures"]
            )
        )

    def test_v2_d09_gate_requires_paired_fixture_metadata_and_whole_layout(self):
        report = self._green_report()

        mutated = copy.deepcopy(report)
        mutated["stages"]["sealed"]["baseline"]["facts"][
            "meta_fixture_digest"
        ] = None
        mutated["stages"]["sealed"]["archive"]["facts"][
            "meta_fixture_digest"
        ] = None
        gate = accounting.evaluate_accounting_evidence(
            mutated, artifact_root=None
        )
        lifecycle = gate["checks"]["v2_d09_lifecycle"]
        self.assertEqual(lifecycle["status"], "FAIL")
        self.assertTrue(
            any(
                "paired baseline fixture metadata is missing" in failure
                for failure in lifecycle["failures"]
            )
        )
        self.assertTrue(
            any(
                "paired archive fixture metadata is missing" in failure
                for failure in lifecycle["failures"]
            )
        )
        self.assertEqual(gate["status"], "FAIL")

        mutated = copy.deepcopy(report)
        whole = mutated["stages"]["sealed"]["archive"]["reclamation"][
            "reclaimed"
        ]["whole_layout"]
        whole["reclaimed_raw_bytes"] += 1
        gate = accounting.evaluate_accounting_evidence(
            mutated, artifact_root=None
        )
        reclamation = gate["checks"]["v2_d09_reclamation"]
        self.assertEqual(reclamation["status"], "FAIL")
        self.assertTrue(
            any(
                "whole-layout reclaimed raw disagrees" in failure
                for failure in reclamation["failures"]
            )
        )
        self.assertEqual(gate["status"], "FAIL")

    def test_v2_d09_gate_exact_thirty_percent_ceiling_boundary(self):
        report = self._green_report()
        baseline_allocated = 100000
        exact_allocated = (
            baseline_allocated
            * accounting.D08_SIZE_NUMERATOR
            // accounting.D08_SIZE_DENOMINATOR
        )

        def at_boundary(archive_allocated):
            mutated = copy.deepcopy(report)
            for stage in accounting.STAGES:
                for arm in accounting.ARMS:
                    mutated["stages"][stage][arm]["inventory"][
                        "allocated_bytes"
                    ] = (
                        baseline_allocated
                        if arm == "baseline"
                        else archive_allocated
                    )
            return mutated

        gate = accounting.evaluate_accounting_evidence(
            at_boundary(exact_allocated), artifact_root=None
        )
        physical = gate["checks"]["v2_d09_physical"]
        self.assertEqual(physical["status"], "PASS")
        self.assertTrue(physical["passed"])
        for stage in accounting.STAGES:
            self.assertTrue(physical["stages"][stage]["passed"])
            self.assertEqual(
                physical["stages"][stage]["archive_baseline_ratio"],
                0.3,
            )

        gate = accounting.evaluate_accounting_evidence(
            at_boundary(exact_allocated + 1), artifact_root=None
        )
        physical = gate["checks"]["v2_d09_physical"]
        self.assertEqual(physical["status"], "FAIL")
        self.assertFalse(physical["passed"])
        for stage in accounting.STAGES:
            self.assertFalse(physical["stages"][stage]["passed"])
            self.assertGreater(
                physical["stages"][stage]["archive_baseline_ratio"],
                0.3,
            )
        self.assertTrue(
            any(
                "exceeds the 0.30 ratio ceiling" in failure
                for failure in physical["failures"]
            )
        )

    def test_v2_d09_gate_rejects_tampered_stored_artifact(self):
        report = self._green_report()
        self.assertEqual(report["gate"]["status"], "PASS")
        root = self.root / "evidence"
        artifact = root / "post_checkpoint" / "baseline" / "history.sqlite"
        self.assertTrue(artifact.exists())
        with artifact.open("ab") as stream:
            stream.write(b"tampered-stored-artifact")
        gate = accounting.evaluate_accounting_evidence(
            report, artifact_root=root
        )
        inventory = gate["checks"]["v2_d09_inventory"]
        self.assertEqual(inventory["status"], "FAIL")
        self.assertTrue(inventory["failures"])
        self.assertEqual(gate["status"], "FAIL")

    def test_v2_d09_gate_reads_evidence_from_stdin(self):
        report = self._green_report()
        root = self.root / "evidence"
        payload = json.dumps(report)
        stdout = io.StringIO()
        with mock.patch.object(sys, "stdin", io.StringIO(payload)), mock.patch.object(
            sys, "stdout", stdout
        ):
            status = accounting.main(
                [
                    "gate",
                    "--evidence",
                    "-",
                    "--artifact-root",
                    str(root),
                ]
            )
        self.assertEqual(status, 0)
        gate = json.loads(stdout.getvalue())
        self.assertEqual(gate["status"], "PASS")
        self.assertEqual(
            gate["artifact_root"], str(root)
        )


if __name__ == "__main__":
    unittest.main()
