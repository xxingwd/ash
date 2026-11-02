import contextlib
import io
import sqlite3
import unittest
from unittest.mock import patch

from migration import mutable_parts
from migration_fixture import MigrationFixture, load_migration

migration = load_migration(15)


class ExecutionDiffRetirementTests(MigrationFixture, unittest.TestCase):
    def setUp(self):
        super().setUp()
        with contextlib.redirect_stdout(io.StringIO()):
            for version in (11, 12, 13, 14):
                load_migration(version).migrate(self.path, True)
        with mutable_parts(self.connection, ("message_file_change_insert", "message_identity_update")):
            self.connection.execute("""
                INSERT INTO message_file_changes(message_id,position,path,status,stats,patch)
                VALUES('m',0,'result.txt','modified','{"kind":"lines","added":2,"deleted":1}','private patch')
            """)
            self.connection.execute("UPDATE messages SET public_bytes=public_bytes+100000")
        self.connection.commit()

    def migrate(self, write=True):
        with contextlib.redirect_stdout(io.StringIO()):
            return migration.migrate(self.path, write)

    def facts(self):
        result = {}
        tables = [row[0] for row in self.connection.execute(
            "SELECT name FROM sqlite_master WHERE type='table' AND name!='message_file_changes'"
        )]
        for table in tables:
            columns = [row[1] for row in self.connection.execute(f'PRAGMA table_info("{table}")')
                       if row[1] != 'public_bytes']
            projection = ','.join(f'"{column}"' for column in columns)
            result[table] = self.connection.execute(f'SELECT {projection} FROM "{table}" ORDER BY rowid').fetchall()
        return result

    def test_full_upgrade_chain_preserves_facts_and_backups_retired_patches(self):
        before = self.facts()
        backup = self.migrate()
        self.assertEqual(self.connection.execute("PRAGMA user_version").fetchone()[0], 15)
        self.assertEqual(self.facts(), before)
        self.assertEqual(self.connection.execute(
            "SELECT name FROM sqlite_master WHERE name LIKE 'message_file_change%'"
        ).fetchall(), [])
        self.assertEqual(self.connection.execute("PRAGMA foreign_key_check").fetchall(), [])
        with contextlib.closing(sqlite3.connect(backup)) as saved:
            self.assertEqual(saved.execute("PRAGMA user_version").fetchone()[0], 14)
            self.assertEqual(saved.execute("SELECT patch FROM message_file_changes").fetchone()[0], 'private patch')
        self.assertLess(self.connection.execute("SELECT public_bytes FROM messages").fetchone()[0], 100000)
        self.assertIsNone(self.migrate())
        with self.assertRaisesRegex(sqlite3.IntegrityError, 'immutable'):
            self.connection.execute("UPDATE messages SET created_at='changed'")

    def test_preview_keeps_schema_facts_and_patch_without_creating_backup(self):
        before = self.facts()
        self.assertIsNone(self.migrate(False))
        self.assertEqual(self.facts(), before)
        self.assertEqual(self.connection.execute("PRAGMA user_version").fetchone()[0], 14)
        self.assertEqual(self.connection.execute("SELECT patch FROM message_file_changes").fetchone()[0], 'private patch')
        self.assertEqual(list(self.path.glob('*.before-schema15-*.bak')), [])

    def test_failure_rolls_back_dropped_table_budget_and_guards(self):
        before = self.facts()
        budget = self.connection.execute("SELECT public_bytes FROM messages").fetchone()[0]
        apply = migration.apply
        def fail(connection):
            apply(connection)
            raise ValueError('injected failure')
        with patch.object(migration, 'apply', fail), self.assertRaisesRegex(ValueError, 'injected failure'):
            self.migrate()
        self.assertEqual(self.facts(), before)
        self.assertEqual(self.connection.execute("PRAGMA user_version").fetchone()[0], 14)
        self.assertEqual(self.connection.execute("SELECT public_bytes FROM messages").fetchone()[0], budget)
        self.assertEqual(self.connection.execute("SELECT patch FROM message_file_changes").fetchone()[0], 'private patch')
        with self.assertRaisesRegex(sqlite3.IntegrityError, 'immutable'):
            self.connection.execute("UPDATE messages SET created_at='changed'")


if __name__ == '__main__':
    unittest.main()
