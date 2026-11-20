import contextlib
import fcntl
import io
import json
import re
import sqlite3
import unittest
from unittest.mock import patch

from migration_fixture import load_migration
import test_migrate_schema25 as source_fixture

migration = load_migration(26)
previous = load_migration(25)

EXPECTED_GOALS_SCHEMA = """CREATE TABLE goals(
 session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
 revision INTEGER NOT NULL CHECK(revision>0),
 goal TEXT CHECK(goal IS NULL OR json_valid(goal)),
 updated_by TEXT CHECK(updated_by IS NULL OR json_valid(updated_by))
);"""


def normalized(sql):
    return re.sub(r'\s+|"', '', sql).rstrip(';').casefold()


class GoalMigrationTests(unittest.TestCase):
    def setUp(self):
        source_fixture.GenericBotMigrationTests.setUp(self)
        previous.apply(self.c, True)
        self.c.execute('PRAGMA user_version=25')
        self.c.commit()

    facts = source_fixture.GenericBotMigrationTests.facts
    objects = source_fixture.GenericBotMigrationTests.objects

    def migrate(self, write=True):
        with contextlib.redirect_stdout(io.StringIO()):
            return migration.migrate(self.path, write)

    def goal_sql(self, connection=None):
        connection = connection or self.c
        row = connection.execute(
            "SELECT sql FROM sqlite_master WHERE type='table' AND name='goals'"
        ).fetchone()
        return row[0] if row else None

    def test_adds_only_goals_preserves_schema25_facts_and_creates_a_private_backup(self):
        before = self.facts()
        objects = self.objects()
        backup = self.migrate()
        after = self.facts()

        self.assertEqual(set(after) - set(before), {'goals'})
        self.assertEqual(after['goals'], [])
        for table in before:
            self.assertEqual(after[table], before[table], table)
        self.assertEqual(normalized(self.goal_sql()), normalized(EXPECTED_GOALS_SCHEMA))
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 26)
        self.assertEqual(self.c.execute('PRAGMA foreign_key_check').fetchall(), [])
        self.assertEqual(self.c.execute('PRAGMA integrity_check').fetchone()[0], 'ok')
        self.assertEqual(backup.stat().st_mode & 0o777, 0o600)
        with contextlib.closing(sqlite3.connect(backup)) as saved:
            self.assertEqual(self.facts(saved), before)
            self.assertEqual(saved.execute('PRAGMA user_version').fetchone()[0], 25)
            self.assertIsNone(self.goal_sql(saved))
        self.assertIsNone(self.migrate())
        self.assertEqual(self.facts(), after)
        self.assertEqual(
            [item for item in self.objects() if item[1] not in {'goals', 'sqlite_autoindex_goals_1'}],
            objects,
        )

    def test_goal_table_is_a_tombstone_with_positive_revisions_and_json_facts(self):
        self.migrate()
        session = self.c.execute(
            "SELECT id FROM sessions WHERE parent_id IS NULL LIMIT 1"
        ).fetchone()[0]
        self.c.execute(
            "INSERT INTO goals(session_id,revision,goal,updated_by) VALUES(?1,?2,NULL,NULL)",
            (session, 1),
        )
        row = self.c.execute(
            "SELECT revision,goal,updated_by FROM goals"
        ).fetchone()
        self.assertEqual(row, (1, None, None))
        with self.assertRaises(sqlite3.IntegrityError):
            self.c.execute(
                "UPDATE goals SET revision=0 WHERE session_id=?1",
                (session,),
            )
        with self.assertRaises(sqlite3.IntegrityError):
            self.c.execute(
                "UPDATE goals SET goal='not-json' WHERE session_id=?1",
                (session,),
            )
        with self.assertRaises(sqlite3.IntegrityError):
            self.c.execute(
                "UPDATE goals SET updated_by='not-json' WHERE session_id=?1",
                (session,),
            )

    def test_preview_running_host_wrong_versions_and_existing_goals_do_not_write(self):
        before, objects = self.facts(), self.objects()
        self.assertIsNone(self.migrate(False))
        self.assertEqual((self.facts(), self.objects()), (before, objects))
        self.assertEqual(list(self.path.glob('*.bak')), [])

        with (self.path / 'ash.lock').open('a') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with self.assertRaisesRegex(ValueError, 'Ash is running'):
                self.migrate()
        self.assertEqual(list(self.path.glob('*.bak')), [])

        for version in [24, 27]:
            self.c.execute(f'PRAGMA user_version={version}')
            self.c.commit()
            with self.assertRaisesRegex(ValueError, f'requires schema 25; found {version}'):
                self.migrate()
        self.assertEqual(list(self.path.glob('*.bak')), [])

        self.c.execute('PRAGMA user_version=25')
        self.c.execute('CREATE TABLE goals(session_id TEXT PRIMARY KEY)')
        self.c.commit()
        before_existing, objects_existing = self.facts(), self.objects()
        with self.assertRaisesRegex(ValueError, 'goals already exists'):
            self.migrate()
        self.assertEqual((self.facts(), self.objects()), (before_existing, objects_existing))
        self.assertEqual(list(self.path.glob('*.bak')), [])

    def test_failure_rolls_back_the_goal_table_and_version_then_can_retry(self):
        before, objects = self.facts(), self.objects()
        original = migration.apply

        def fail(c):
            original(c)
            raise ValueError('injected Goal schema failure')

        with patch.object(migration, 'apply', fail), self.assertRaisesRegex(ValueError, 'injected Goal'):
            self.migrate()
        self.assertEqual(self.facts(), before)
        self.assertEqual(self.objects(), objects)
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 25)
        backups = list(self.path.glob('*.bak'))
        self.assertEqual(len(backups), 1)
        with contextlib.closing(sqlite3.connect(backups[0])) as saved:
            self.assertEqual(self.facts(saved), before)
        self.migrate()
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 26)
        self.assertIsNotNone(self.goal_sql())


if __name__ == '__main__':
    unittest.main()