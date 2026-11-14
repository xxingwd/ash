import contextlib
import io
import sqlite3
import unittest
from unittest.mock import patch

from migration_fixture import load_migration
import test_migrate_schema22 as source_fixture

migration = load_migration(23)
previous = load_migration(22)


class HostOperationMigrationTests(unittest.TestCase):
    def setUp(self):
        source_fixture.BotModelMigrationTests.setUp(self)
        previous.apply(self.c)
        self.c.execute('PRAGMA user_version=22')
        self.c.execute("INSERT INTO agent_creations VALUES('two','one','original-tool','u','{\"frozen\":true}')")
        self.c.commit()

    facts = source_fixture.BotModelMigrationTests.facts
    objects = source_fixture.BotModelMigrationTests.objects

    def migrate(self, write=True):
        with contextlib.redirect_stdout(io.StringIO()):
            return migration.migrate(self.path, write)

    def test_preserves_all_facts_tool_identities_and_backup_then_allows_host_keys(self):
        before = self.facts()
        backup = self.migrate()
        after = self.facts()
        for table in before:
            expected = [row + (None,) for row in before[table]] if table == 'agent_creations' else before[table]
            self.assertEqual(after[table], expected, table)
        self.assertEqual(after['host_operations'], [])
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 23)
        self.assertEqual(self.c.execute('PRAGMA foreign_key_check').fetchall(), [])
        self.assertEqual(self.c.execute('PRAGMA integrity_check').fetchone()[0], 'ok')
        self.assertEqual(backup.stat().st_mode & 0o777, 0o600)
        with contextlib.closing(sqlite3.connect(backup)) as saved:
            self.assertEqual(self.facts(saved), before)
            self.assertEqual(saved.execute('PRAGMA user_version').fetchone()[0], 22)
        backups = list(self.path.glob('*.bak'))
        self.assertIsNone(self.migrate())
        self.assertEqual(self.facts(), after)
        self.assertEqual(list(self.path.glob('*.bak')), backups)
        self.c.execute("DELETE FROM agent_creations")
        self.c.execute("INSERT INTO agent_creations VALUES('two','one',NULL,'u','{}','op')")
        with self.assertRaises(sqlite3.IntegrityError):
            self.c.execute("UPDATE agent_creations SET source_part='fake-tool'")
        with self.assertRaises(sqlite3.IntegrityError):
            self.c.execute("UPDATE agent_creations SET source_operation=NULL")

    def test_receipt_survives_target_deletion_but_not_owner_deletion(self):
        self.migrate()
        self.c.execute("INSERT INTO host_operations VALUES('one','op','{}','{\"target\":\"two\"}')")
        self.c.execute("DELETE FROM sessions WHERE id='two'")
        self.assertEqual(self.c.execute('SELECT count(*) FROM host_operations').fetchone()[0], 1)
        self.c.execute("DELETE FROM sessions WHERE id='one'")
        self.assertEqual(self.c.execute('SELECT count(*) FROM host_operations').fetchone()[0], 0)
        self.c.commit()

    def test_preview_does_not_write_and_apply_failure_rolls_back_rebuild(self):
        facts, objects = self.facts(), self.objects()
        self.assertIsNone(self.migrate(False))
        self.assertEqual(self.facts(), facts)
        self.assertEqual(self.objects(), objects)
        self.assertEqual(list(self.path.glob('*.bak')), [])
        original = migration.apply
        def fail(c):
            original(c)
            raise ValueError('injected operation migration failure')
        with patch.object(migration, 'apply', fail), self.assertRaisesRegex(ValueError, 'injected operation'):
            self.migrate()
        self.assertEqual(self.facts(), facts)
        self.assertEqual(self.objects(), objects)
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 22)

    def test_rejects_wrong_shape_before_backup(self):
        self.c.execute('ALTER TABLE agent_creations ADD COLUMN obsolete TEXT')
        self.c.commit()
        facts, objects = self.facts(), self.objects()
        for write in [False, True]:
            with self.assertRaisesRegex(ValueError, 'unexpected agent_creations shape'):
                self.migrate(write)
        self.assertEqual(self.facts(), facts)
        self.assertEqual(self.objects(), objects)
        self.assertEqual(list(self.path.glob('*.bak')), [])

    def test_rejects_old_and_heterogeneous_versions(self):
        for version in [19, 20, 21, 24]:
            self.c.execute(f'PRAGMA user_version={version}')
            self.c.commit()
            with self.assertRaisesRegex(ValueError, f'requires schema 22; found {version}'):
                self.migrate()
        self.assertEqual(list(self.path.glob('*.bak')), [])

    def test_running_ash_blocks_apply(self):
        import fcntl
        with (self.path / 'ash.lock').open('a') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with self.assertRaisesRegex(ValueError, 'Ash is running'):
                self.migrate()
        self.assertEqual(list(self.path.glob('*.bak')), [])


if __name__ == '__main__':
    unittest.main()
