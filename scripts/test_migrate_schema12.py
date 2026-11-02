import contextlib
import fcntl
import importlib.util
import io
import json
import sqlite3
import unittest
from pathlib import Path

from migration_fixture import MigrationFixture, load_migration

SPEC = importlib.util.spec_from_file_location(
    "migrate_schema12", Path(__file__).with_name("migrate-schema12.py")
)
migration = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(migration)


class PreviewMigrationTests(MigrationFixture, unittest.TestCase):
    # Reuse the real schema 10 fixture and its preservation checks; upgrade it to 11 first.
    def setUp(self):
        super().setUp()
        with contextlib.redirect_stdout(io.StringIO()):
            load_migration(11).migrate(self.path, True)

    def migrate(self, write=True):
        with contextlib.redirect_stdout(io.StringIO()):
            return migration.migrate(self.path, write)

    def test_separates_complete_input_and_retains_all_other_bytes_and_guards(self):
        before = self.connection.execute(
            "SELECT result_payload,provider FROM message_parts"
        ).fetchone()
        backup = self.migrate()
        self.assertEqual(
            self.connection.execute("PRAGMA user_version").fetchone()[0], 12
        )
        with contextlib.closing(sqlite3.connect(backup)) as saved:
            self.assertEqual(saved.execute("PRAGMA user_version").fetchone()[0], 11)
            self.assertIn(
                "input",
                json.loads(
                    saved.execute("SELECT payload FROM message_parts").fetchone()[0]
                )["progress"],
            )
        payload, arguments, result, provider = self.connection.execute(
            "SELECT payload,input_payload,result_payload,provider FROM message_parts"
        ).fetchone()
        public = json.loads(payload)
        self.assertNotIn("input", public["progress"])
        self.assertEqual(json.loads(arguments), self.body["progress"]["input"])
        self.assertEqual((result, provider), before)
        self.assertEqual(
            public["progress"]["preview"]["resource"],
            {"kind": "session", "session_id": self.target},
        )
        self.assertEqual(
            self.connection.execute(
                "SELECT media_type,data FROM part_images"
            ).fetchone(),
            ("image/png", b"history image"),
        )
        self.assertIsNone(self.migrate())
        self.assertEqual(backup.stat().st_mode & 0o777, 0o600)
        for column in ("payload", "input_payload", "result_payload"):
            with self.assertRaisesRegex(sqlite3.IntegrityError, "immutable"):
                self.connection.execute(f"UPDATE message_parts SET {column}='{{}}'")
            self.connection.rollback()

    def test_preview_lock_and_invalid_rows_are_atomic(self):
        self.migrate(False)
        self.assertEqual(
            self.connection.execute("PRAGMA user_version").fetchone()[0], 11
        )
        with (self.path / "ash.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with self.assertRaisesRegex(ValueError, "Ash is running"):
                self.migrate()
        self.connection.execute("DROP TRIGGER message_part_update")
        self.connection.execute("UPDATE message_parts SET payload='{}'")
        self.connection.executescript(
            "CREATE TRIGGER message_part_update BEFORE UPDATE ON message_parts BEGIN SELECT RAISE(ABORT,'immutable'); END;"
        )
        self.connection.commit()
        with self.assertRaises(KeyError):
            self.migrate()
        self.assertEqual(
            self.connection.execute("PRAGMA user_version").fetchone()[0], 11
        )
        self.assertNotIn(
            "input_payload",
            [
                row[1]
                for row in self.connection.execute("PRAGMA table_info(message_parts)")
            ],
        )
        with self.assertRaisesRegex(sqlite3.IntegrityError, "immutable"):
            self.connection.execute("UPDATE message_parts SET payload='{}'")

    def test_large_edit_parameters_leave_a_small_preview_and_failed_calls_have_no_counts(
        self,
    ):
        args = {
            "path": "a.rs",
            "edits": [
                {
                    "oldText": "context\nold\nend\n",
                    "newText": "context\nnew\nextra\nend\n",
                }
            ],
            "private": "x" * 1000000,
        }
        body = {
            "kind": "tool",
            "name": "edit",
            "progress": {
                "kind": "finished",
                "input": args,
                "result": {"success": True, "targets": []},
            },
        }
        public, stored = migration.split(body)
        self.assertEqual(json.loads(stored), args)
        self.assertLess(len(json.dumps(public)), 500)
        self.assertIsNone(public["progress"]["preview"]["changes"])
        saved = {"Ok": {"changes": {"additions": 1, "deletions": 1}}}
        self.assertEqual(
            migration.preview("edit", args, {"success": True}, saved["Ok"])["changes"],
            saved["Ok"]["changes"],
        )
        self.assertIsNone(
            migration.preview("edit", args, {"success": False})["changes"]
        )
        self.assertIsNone(
            migration.preview("webfetch", {"url": "javascript:alert(1)"}, None)[
                "resource"
            ]
        )
        for value in ("malformed {", None, 123):
            part = {
                "kind": "tool",
                "name": "custom",
                "progress": {
                    "kind": "preparing" if isinstance(value, str) else "running",
                    "input_text" if isinstance(value, str) else "input": value,
                },
            }
            public, stored = migration.split(part)
            self.assertEqual(json.loads(stored), value)
            self.assertNotIn("input", public["progress"])


if __name__ == "__main__":
    unittest.main()
