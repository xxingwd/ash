"""Run with: python3 -m unittest discover -s scripts -p 'test_repair*.py'."""

import contextlib
import fcntl
import importlib.util
import io
import json
from pathlib import Path
import sqlite3
import tempfile
import unittest


SCRIPT = Path(__file__).with_name("repair-summary-context.py")
SPEC = importlib.util.spec_from_file_location("repair_summary_context", SCRIPT)
repair = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(repair)
SCHEMA = (SCRIPT.parent / "fixtures/messages-schema10.sql").read_text()


class RepairSummaryContextTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.directory = Path(self.temp.name)
        self.database = self.directory / "ash.sqlite3"
        self.connection = sqlite3.connect(self.database)
        self.addCleanup(self.connection.close)
        self.connection.executescript("CREATE TABLE sessions(id TEXT PRIMARY KEY);" + SCHEMA)
        self.connection.execute("PRAGMA user_version=10")
        self.connection.execute("INSERT INTO sessions VALUES('session')")
        self.connection.execute(
            "INSERT INTO branches(id,session_id,request) VALUES('branch','session','{}')"
        )
        self.connection.execute(
            "INSERT INTO messages(id,session_id,branch_id,depth,role,kind,"
            "execution_kind,started_at,created_at) "
            "VALUES('message','session','branch',0,'system','compaction','running','t','t')"
        )
        self.values = [{"kind": "instructions", "files": [{"path": "AGENTS.md", "body": "规则"}]}]
        self.add_summary("summary-1", 0, self.values)
        self.add_summary("summary-2", 1, [])
        self.connection.execute(
            "INSERT INTO message_parts VALUES('image','message',2,'image',?,NULL,NULL)",
            (json.dumps({"kind": "image", "media_type": "image/png", "data": [], "alt": None}),),
        )
        self.connection.execute("INSERT INTO part_images VALUES('image',0,?)", (b"image bytes",))
        self.connection.execute(
            "UPDATE messages SET execution_kind='finished',finished_at='t',result='{}'"
        )
        self.connection.commit()

    def add_summary(self, part_id, position, values):
        payload = {"kind": "summary", "progress": {
            "kind": "finished", "text": "summary", "covered_through": "message",
            "elapsed_seconds": 2, "context": values,
        }}
        self.connection.execute(
            "INSERT INTO message_parts VALUES(?,'message',?,'summary',?,NULL,'message')",
            (part_id, position, json.dumps(payload)),
        )

    def run_repair(self, write=True):
        with contextlib.redirect_stdout(io.StringIO()):
            return repair.repair(self.directory, write)

    def snapshot(self):
        return self.connection.execute("SELECT * FROM message_parts ORDER BY position").fetchall()

    def test_preserves_context_order_attachments_and_backup_and_is_idempotent(self):
        original = self.snapshot()
        backup = self.run_repair()
        with contextlib.closing(sqlite3.connect(backup)) as saved:
            self.assertEqual(saved.execute("SELECT * FROM message_parts ORDER BY position").fetchall(), original)
        rows = self.snapshot()
        self.assertEqual([row[3] for row in rows], ["summary", "context_baseline", "summary", "context_baseline", "image"])
        self.assertEqual([row[2] for row in rows], list(range(5)))
        self.assertEqual(json.loads(rows[1][4])["values"], self.values)
        self.assertEqual(json.loads(rows[3][4])["values"], [])
        self.assertNotIn("context", json.loads(rows[0][4])["progress"])
        self.assertEqual(rows[0][0], "summary-1")
        self.assertEqual(rows[0][6], "message")
        self.assertEqual(self.connection.execute("SELECT data FROM part_images").fetchone()[0], b"image bytes")
        self.assertEqual(backup.stat().st_mode & 0o777, 0o600)
        self.assertIsNone(self.run_repair())
        self.assertEqual(self.snapshot(), rows)
        with self.assertRaisesRegex(sqlite3.IntegrityError, "immutable"):
            self.connection.execute("UPDATE message_parts SET payload='{}'")
        self.connection.rollback()

    def test_preview_does_not_modify_or_back_up(self):
        original = self.snapshot()
        self.run_repair(False)
        self.assertEqual(self.snapshot(), original)
        self.assertEqual(list(self.directory.glob("*.bak")), [])

    def test_rejects_running_host(self):
        with (self.directory / "ash.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with self.assertRaisesRegex(ValueError, "Ash is running"):
                self.run_repair()

    def test_rolls_back_parts_and_guards_on_failed_integrity_check(self):
        self.connection.execute("UPDATE branches SET session_id='missing-session'")
        self.connection.commit()
        original = self.snapshot()
        with self.assertRaisesRegex(ValueError, "foreign key"):
            self.run_repair()
        self.assertEqual(self.snapshot(), original)
        self.assertEqual(len(list(self.directory.glob("*.bak"))), 1)
        with self.assertRaisesRegex(sqlite3.IntegrityError, "immutable"):
            self.connection.execute("UPDATE message_parts SET payload='{}'")
        self.connection.rollback()

    def test_rejects_other_schema_versions_without_changing_them(self):
        self.connection.execute("PRAGMA user_version=9")
        with self.assertRaisesRegex(ValueError, "requires schema 10"):
            self.run_repair()
        self.assertEqual(self.connection.execute("PRAGMA user_version").fetchone()[0], 9)

    def insert_existing_baseline(self, values):
        sql = self.connection.execute(
            "SELECT sql FROM sqlite_master WHERE name='message_part_insert'"
        ).fetchone()[0]
        self.connection.execute("DROP TRIGGER message_part_insert")
        self.connection.execute(
            "INSERT INTO message_parts VALUES('baseline','message',3,'context_baseline',?,NULL,NULL)",
            (json.dumps({"kind": "context_baseline", "values": values}),),
        )
        self.connection.execute(sql)
        self.connection.commit()

    def test_reuses_matching_existing_baseline(self):
        self.insert_existing_baseline([])
        # Place it immediately after the final summary by moving the image away.
        self.connection.execute("DROP TRIGGER message_part_update")
        self.connection.execute("UPDATE message_parts SET position=4 WHERE id='image'")
        self.connection.execute("UPDATE message_parts SET position=2 WHERE id='baseline'")
        self.connection.execute(
            "CREATE TRIGGER message_part_update BEFORE UPDATE ON message_parts BEGIN "
            "SELECT RAISE(ABORT,'confirmed parts are immutable'); END"
        )
        self.connection.commit()
        self.run_repair()
        self.assertEqual(sum(row[3] == "context_baseline" for row in self.snapshot()), 2)
        self.assertIn("baseline", [row[0] for row in self.snapshot()])


if __name__ == "__main__":
    unittest.main()
