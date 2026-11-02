import contextlib
import io
import json
import sqlite3
import unittest

from migration_fixture import MigrationFixture, load_migration

migration = load_migration(13)


class ProjectionMigrationTests(MigrationFixture, unittest.TestCase):
    def setUp(self):
        super().setUp()
        with contextlib.redirect_stdout(io.StringIO()):
            load_migration(11).migrate(self.path, True)
            load_migration(12).migrate(self.path, True)

    def migrate(self, write=True):
        with contextlib.redirect_stdout(io.StringIO()):
            return migration.migrate(self.path, write)

    def test_removes_unused_targets_and_preserves_private_facts_and_guards(self):
        before = self.connection.execute(
            "SELECT input_payload,result_payload,provider FROM message_parts"
        ).fetchall()
        backup = self.migrate()
        self.assertEqual(
            self.connection.execute("PRAGMA user_version").fetchone()[0], 13
        )
        self.assertEqual(
            self.connection.execute(
                "SELECT input_payload,result_payload,provider FROM message_parts"
            ).fetchall(),
            before,
        )
        body = json.loads(
            self.connection.execute("SELECT payload FROM message_parts").fetchone()[0]
        )
        self.assertEqual(body["progress"]["result"], {"success": True})
        self.assertEqual(
            self.connection.execute(
                "SELECT media_type,data FROM part_images"
            ).fetchone(),
            ("image/png", b"history image"),
        )
        with contextlib.closing(sqlite3.connect(backup)) as saved:
            self.assertEqual(saved.execute("PRAGMA user_version").fetchone()[0], 12)
        self.assertIsNone(self.migrate())
        with self.assertRaisesRegex(sqlite3.IntegrityError, "immutable"):
            self.connection.execute("UPDATE message_parts SET payload='{}'")

    def test_keeps_only_saved_actual_edit_statistics(self):
        self.connection.execute("DROP TRIGGER message_part_update")
        payload, result = self.connection.execute(
            "SELECT payload,result_payload FROM message_parts"
        ).fetchone()
        body = json.loads(payload)
        body["name"] = "edit"
        body["progress"]["preview"]["changes"] = {"additions": 2, "deletions": 2}
        for stored, expected in [
            (json.loads(result), None),
            (
                {
                    "Ok": {
                        "text": "done",
                        "attachments": [],
                        "changes": {"additions": 1, "deletions": 1},
                    }
                },
                {"additions": 1, "deletions": 1},
            ),
        ]:
            # Exercise the transformation on a fresh transaction for each source result.
            self.connection.execute(
                "UPDATE message_parts SET payload=?,result_payload=?",
                (json.dumps(body), json.dumps(stored)),
            )
            self.connection.executescript(
                "CREATE TRIGGER message_part_update BEFORE UPDATE ON message_parts "
                "BEGIN SELECT RAISE(ABORT,'immutable'); END;"
            )
            self.connection.execute("BEGIN")
            migration.apply(self.connection)
            changed = json.loads(
                self.connection.execute("SELECT payload FROM message_parts").fetchone()[
                    0
                ]
            )
            self.assertEqual(changed["progress"]["preview"]["changes"], expected)
            self.connection.rollback()
            self.connection.execute("DROP TRIGGER message_part_update")

    def test_rolls_back_invalid_rows_and_restores_guards(self):
        self.connection.execute("DROP TRIGGER message_part_update")
        body = json.loads(
            self.connection.execute("SELECT payload FROM message_parts").fetchone()[0]
        )
        del body["progress"]["result"]["targets"]
        self.connection.execute(
            "UPDATE message_parts SET payload=?", (json.dumps(body),)
        )
        self.connection.executescript(
            "CREATE TRIGGER message_part_update BEFORE UPDATE ON message_parts "
            "BEGIN SELECT RAISE(ABORT,'immutable'); END;"
        )
        with self.assertRaises(KeyError):
            self.migrate()
        self.assertEqual(
            self.connection.execute("PRAGMA user_version").fetchone()[0], 12
        )
        self.assertEqual(
            json.loads(
                self.connection.execute("SELECT payload FROM message_parts").fetchone()[
                    0
                ]
            ),
            body,
        )
        with self.assertRaisesRegex(sqlite3.IntegrityError, "immutable"):
            self.connection.execute("UPDATE message_parts SET payload='{}'")

    def test_adds_confirmed_reasoning(self):
        self.connection.execute("DROP TRIGGER message_part_update")
        reasoning = {"kind": "reasoning", "text": "thought", "elapsed_seconds": 1}
        self.connection.execute(
            "UPDATE message_parts SET kind='reasoning',payload=?",
            (json.dumps(reasoning),),
        )
        self.connection.executescript(
            "CREATE TRIGGER message_part_update BEFORE UPDATE ON message_parts "
            "BEGIN SELECT RAISE(ABORT,'immutable'); END;"
        )
        self.migrate()
        body = json.loads(
            self.connection.execute("SELECT payload FROM message_parts").fetchone()[0]
        )
        self.assertIs(body["finished"], True)


if __name__ == "__main__":
    unittest.main()
