"""The Goal input payload compatibility gate changes the version, not historical facts."""
import contextlib
import fcntl
import io
import json
import sqlite3
import unittest
from unittest.mock import patch

from migration_fixture import load_migration
import test_migrate_schema26 as source_fixture

migration = load_migration(27)
previous = load_migration(26)


class GoalContinuationMigrationTests(unittest.TestCase):
    def setUp(self):
        source_fixture.GoalMigrationTests.setUp(self)
        previous.apply(self.c)
        self.c.execute('PRAGMA user_version=26')
        goal = {'content': 'Preserve the current objective', 'progress': 'confirmed fact',
                'state': {'kind': 'active'}}
        self.c.execute('INSERT INTO goals(session_id,revision,goal,updated_by) VALUES(?,7,?,NULL)',
                       ('one', json.dumps(goal)))
        self.c.commit()

    facts = source_fixture.GoalMigrationTests.facts
    objects = source_fixture.GoalMigrationTests.objects

    def migrate(self, write=True):
        with contextlib.redirect_stdout(io.StringIO()):
            return migration.migrate(self.path, write)

    def test_payload_gate_preserves_all_rows_objects_active_goal_and_private_backup(self):
        before, objects = self.facts(), self.objects()
        self.assertIsNone(self.migrate(False))
        self.assertEqual((self.facts(), self.objects()), (before, objects))
        self.assertEqual(list(self.path.glob('*.bak')), [])
        backup = self.migrate()
        self.assertEqual((self.facts(), self.objects()), (before, objects))
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 27)
        self.assertEqual(self.c.execute('PRAGMA foreign_key_check').fetchall(), [])
        self.assertEqual(self.c.execute('PRAGMA integrity_check').fetchone()[0], 'ok')
        self.assertEqual(backup.stat().st_mode & 0o777, 0o600)
        with contextlib.closing(sqlite3.connect(backup)) as saved:
            self.assertEqual(self.facts(saved), before)
            self.assertEqual(saved.execute('PRAGMA user_version').fetchone()[0], 26)
        self.assertIsNone(self.migrate())
        self.assertEqual(list(self.path.glob('*.bak')), [backup])
        self.assertEqual((self.path / 'workspace/keep.txt').read_text(), 'user-owned project files')

    def test_lock_versions_and_mismatched_shape_reject_before_backup_or_writes(self):
        before, objects = self.facts(), self.objects()
        with (self.path / 'ash.lock').open('a') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            self.assertIsNone(self.migrate(False))
            with self.assertRaisesRegex(ValueError, 'Ash is running'):
                self.migrate()
        for version in [25, 28]:
            self.c.execute(f'PRAGMA user_version={version}')
            self.c.commit()
            with self.assertRaisesRegex(ValueError, f'requires schema 26; found {version}'):
                self.migrate()
        self.c.execute('PRAGMA user_version=26')
        self.c.commit()
        self.assertEqual((self.facts(), self.objects()), (before, objects))
        self.assertEqual(list(self.path.glob('*.bak')), [])
        self.c.execute('ALTER TABLE goals ADD COLUMN unexpected TEXT')
        self.c.commit()
        changed, changed_objects = self.facts(), self.objects()
        for write in [False, True]:
            with self.assertRaisesRegex(ValueError, 'unexpected goals shape'):
                self.migrate(write)
        self.assertEqual((self.facts(), self.objects()), (changed, changed_objects))
        self.assertEqual(list(self.path.glob('*.bak')), [])

    def test_interrupted_upgrade_rolls_back_version_and_any_candidate_mutation(self):
        before, objects = self.facts(), self.objects()
        original = migration.apply

        def fail(c):
            original(c)
            c.execute('UPDATE goals SET revision=revision+1')
            raise ValueError('injected payload gate failure')

        with patch.object(migration, 'apply', fail), self.assertRaisesRegex(ValueError, 'injected'):
            self.migrate()
        self.assertEqual((self.facts(), self.objects()), (before, objects))
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 26)
        self.assertEqual(len(list(self.path.glob('*.bak'))), 1)
        self.migrate()
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 27)
        self.assertEqual((self.facts(), self.objects()), (before, objects))


if __name__ == '__main__':
    unittest.main()
