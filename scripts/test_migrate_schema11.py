import contextlib
import fcntl
import importlib.util
import io
import json
import sqlite3
import unittest
from pathlib import Path

SPEC = importlib.util.spec_from_file_location(
    "migrate_schema11", Path(__file__).with_name("migrate-schema11.py")
)
migration = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(migration)
from migration_fixture import MigrationFixture


class MigrationTests(MigrationFixture, unittest.TestCase):
    def migrate(self, write=True):
        with contextlib.redirect_stdout(io.StringIO()):
            return migration.migrate(self.path, write)

    def test_preserves_facts_and_bytes_and_backs_up_before_an_idempotent_upgrade(self):
        backup = self.migrate()
        self.assertEqual(
            self.connection.execute("PRAGMA user_version").fetchone()[0], 11
        )
        with contextlib.closing(sqlite3.connect(backup)) as saved:
            self.assertEqual(saved.execute("PRAGMA user_version").fetchone()[0], 10)
            self.assertEqual(
                json.loads(
                    saved.execute("SELECT payload FROM message_parts").fetchone()[0]
                ),
                self.body,
            )
        payload, result, provider = self.connection.execute(
            "SELECT payload,result_payload,provider FROM message_parts"
        ).fetchone()
        body = json.loads(payload)
        self.assertEqual(body["progress"]["input"], self.body["progress"]["input"])
        self.assertEqual(
            body["progress"]["result"], {"success": True, "targets": [self.target]}
        )
        self.assertEqual(json.loads(result), self.result)
        self.assertEqual(provider, "private")
        self.assertEqual(
            self.connection.execute(
                "SELECT media_type,data FROM part_images"
            ).fetchone(),
            ("image/png", b"history image"),
        )
        self.assertLess(
            self.connection.execute("SELECT public_bytes FROM messages").fetchone()[0],
            2000,
        )
        self.assertEqual(backup.stat().st_mode & 0o777, 0o600)
        self.assertIsNone(self.migrate())
        for query in (
            "UPDATE message_parts SET payload='{}'",
            "UPDATE part_images SET data=x'00'",
            "UPDATE messages SET result='{}'",
        ):
            with self.assertRaisesRegex(sqlite3.IntegrityError, "immutable"):
                self.connection.execute(query)
            self.connection.rollback()

    def test_preview_and_a_running_host_leave_the_database_untouched(self):
        self.migrate(False)
        self.assertEqual(
            self.connection.execute("PRAGMA user_version").fetchone()[0], 10
        )
        self.assertEqual(list(self.path.glob("*.bak")), [])
        with (self.path / "ash.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with self.assertRaisesRegex(ValueError, "Ash is running"):
                self.migrate()

    def test_a_missing_image_rolls_back_data_ddl_and_guards(self):
        self.connection.execute("DELETE FROM part_images")
        self.connection.commit()
        with self.assertRaisesRegex(ValueError, "image ownership/count mismatch"):
            self.migrate()
        self.assertEqual(
            self.connection.execute("PRAGMA user_version").fetchone()[0], 10
        )
        self.assertNotIn(
            "result_payload",
            [
                row[1]
                for row in self.connection.execute("PRAGMA table_info(message_parts)")
            ],
        )
        self.assertEqual(
            json.loads(
                self.connection.execute("SELECT payload FROM message_parts").fetchone()[
                    0
                ]
            ),
            self.body,
        )
        with self.assertRaisesRegex(sqlite3.IntegrityError, "immutable"):
            self.connection.execute("UPDATE message_parts SET payload='{}'")

    def test_failed_and_empty_results_and_nested_images_keep_their_distinct_meanings(
        self,
    ):
        for result, expected in (
            ({"Err": "complete error"}, False),
            ({"Ok": {"text": "", "attachments": []}}, True),
        ):
            body = json.loads(json.dumps(self.body))
            body["progress"]["result"] = result
            public, stored, images = migration.split(body)
            self.assertEqual(
                public["progress"]["result"], {"success": expected, "targets": []}
            )
            self.assertEqual(stored, result)
            self.assertEqual(images, [])
        body = json.loads(json.dumps(self.body))
        body["progress"]["result"]["Ok"]["messages"] = [
            {
                "session_id": self.target,
                "input": {
                    "content": [
                        {"Text": "hello"},
                        {"Image": {"media_type": "image/jpeg", "data": []}},
                    ]
                },
            }
        ]
        public, _, images = migration.split(body)
        self.assertEqual(images, ["image/png", "image/jpeg"])
        self.assertEqual(public["progress"]["result"]["targets"], [self.target])


if __name__ == "__main__":
    unittest.main()
