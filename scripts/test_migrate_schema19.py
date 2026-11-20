import contextlib
import io
import re
import sqlite3
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from migration_fixture import load_migration, seed_withdrawn_promotions

migration = load_migration(19)
ROOT = Path(__file__).parent.parent
SCHEMA18 = (ROOT / 'scripts/fixtures/app-schema18.sql').read_text()
MESSAGES = (ROOT / 'scripts/fixtures/messages-schema19.sql').read_text()


class ProjectOrderMigrationTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.path = Path(self.directory.name)
        self.c = sqlite3.connect(self.path / 'ash.sqlite3')
        self.addCleanup(self.c.close)
        self.c.executescript(SCHEMA18 + MESSAGES)
        self.c.execute('PRAGMA user_version=18')
        self.c.executemany('INSERT INTO projects(id,directory,name,archived) VALUES(?,?,?,?)',
                           [('z', '/z', None, 0), ('a', '/a', 'archived', 1), ('m', '/m', None, 0)])
        self.c.execute("UPDATE projects SET rowid=100 WHERE id='m'")
        self.c.execute("INSERT INTO preferences VALUES('model','p/m')")
        self.c.commit()

    def migrate(self, write=True):
        with contextlib.redirect_stdout(io.StringIO()):
            return migration.migrate(self.path, write)

    def facts(self, c=None, omit_order=False):
        c = c or self.c
        result = {}
        for table, in c.execute("SELECT name FROM sqlite_master WHERE type='table'"):
            columns = [row[1] for row in c.execute(f'PRAGMA table_info("{table}")')
                       if not (omit_order and table == 'projects' and row[1] == 'sort_order')]
            names = ','.join(f'"{name}"' for name in columns)
            result[table] = c.execute(f'SELECT rowid,{names} FROM "{table}" ORDER BY rowid').fetchall()
        return result

    def test_rowid_order_preserves_archived_projects_all_facts_and_backup(self):
        facts = self.facts()
        backup = self.migrate()
        self.assertEqual(self.c.execute('SELECT id,sort_order FROM projects ORDER BY sort_order').fetchall(),
                         [('z', 0), ('a', 1), ('m', 2)])
        self.assertEqual(self.facts(omit_order=True), facts)
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 19)
        self.assertEqual(self.c.execute('PRAGMA foreign_key_check').fetchall(), [])
        self.assertEqual(self.c.execute('PRAGMA integrity_check').fetchone()[0], 'ok')
        self.assertEqual(backup.stat().st_mode & 0o777, 0o600)
        with contextlib.closing(sqlite3.connect(backup)) as saved:
            self.assertEqual(self.facts(saved), facts)
            self.assertEqual(saved.execute('PRAGMA user_version').fetchone()[0], 18)
        migrated = self.facts()
        self.assertIsNone(self.migrate())
        self.assertEqual(self.facts(), migrated)

    def test_schema19_adds_only_the_project_order_column(self):
        self.migrate()
        with contextlib.closing(sqlite3.connect(':memory:')) as source:
            source.executescript(SCHEMA18 + MESSAGES)
            tables = "SELECT name FROM sqlite_master WHERE type='table' ORDER BY name"
            self.assertEqual(self.c.execute(tables).fetchall(), source.execute(tables).fetchall())
            for table, in source.execute(tables):
                pragma = f'PRAGMA table_info("{table}")'
                columns = source.execute(pragma).fetchall()
                if table == 'projects':
                    columns.append((len(columns), 'sort_order', 'INTEGER', 1, '0', 0))
                self.assertEqual(self.c.execute(pragma).fetchall(), columns, table)
            non_tables = "SELECT type,name,sql FROM sqlite_master WHERE type!='table' ORDER BY type,name"
            self.assertEqual(self.c.execute(non_tables).fetchall(), source.execute(non_tables).fetchall())

    def test_preview_and_failure_leave_old_schema_and_facts_untouched(self):
        facts = self.facts()
        schema = self.c.execute('SELECT * FROM sqlite_master').fetchall()
        self.assertIsNone(self.migrate(False))
        self.assertEqual(list(self.path.glob('*.before-schema19-*.bak')), [])
        apply = migration.apply
        def fail(c):
            apply(c)
            raise ValueError('injected failure')
        with patch.object(migration, 'apply', fail), self.assertRaisesRegex(ValueError, 'injected failure'):
            self.migrate()
        self.assertEqual(self.facts(), facts)
        self.assertEqual(self.c.execute('SELECT * FROM sqlite_master').fetchall(), schema)
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 18)

    def test_empty_project_list_accepts_first_append(self):
        self.c.execute('DELETE FROM projects')
        self.c.commit()
        self.migrate()
        self.c.execute("INSERT INTO projects(id,directory,sort_order) VALUES('first','/first',(SELECT coalesce(max(sort_order),-1)+1 FROM projects))")
        self.assertEqual(self.c.execute('SELECT sort_order FROM projects').fetchall(), [(0,)])

    def test_running_ash_blocks_apply(self):
        import fcntl
        with (self.path / 'ash.lock').open('a') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with self.assertRaisesRegex(ValueError, 'Ash is running'):
                self.migrate()
        self.assertEqual(list(self.path.glob('*.before-schema19-*.bak')), [])

    def test_full_historical_upgrade_chain_reaches_schema19(self):
        from migration_fixture import MigrationFixture
        fixture = MigrationFixture()
        fixture.addCleanup = self.addCleanup
        fixture.setUp()
        projects = re.search(r'CREATE TABLE projects\(.*?;', SCHEMA18).group(0)
        fixture.connection.execute(projects)
        fixture.connection.execute("INSERT INTO projects(id,directory) VALUES('project','/project')")
        fixture.connection.commit()
        with contextlib.redirect_stdout(io.StringIO()):
            for version in range(11, 20):
                load_migration(version).migrate(fixture.path, True)
        self.assertEqual(fixture.connection.execute('PRAGMA user_version').fetchone()[0], 19)
        self.assertEqual(fixture.connection.execute('SELECT id,sort_order FROM projects').fetchall(), [('project', 0)])
        self.assertEqual(fixture.connection.execute('SELECT id FROM messages').fetchall(), [('m',)])
        self.assertEqual(fixture.connection.execute('PRAGMA foreign_key_check').fetchall(), [])

    def test_repairs_only_withdrawn_followup_promotions_including_copied_histories(self):
        targets = seed_withdrawn_promotions(self.c)
        before = self.facts()
        index = 1 + [row[1] for row in self.c.execute('PRAGMA table_info(messages)')].index('steer_by')
        expected = {table: list(rows) for table, rows in before.items()}
        for position, row in enumerate(expected['messages']):
            if row[1] in targets:
                row = list(row)
                row[index] = None
                expected['messages'][position] = tuple(row)
        backup = self.migrate()
        self.assertEqual(self.facts(omit_order=True), expected)
        with contextlib.closing(sqlite3.connect(backup)) as saved:
            self.assertEqual(self.facts(saved), before)
        self.assertEqual(self.c.execute('PRAGMA foreign_key_check').fetchall(), [])
        self.assertEqual(self.c.execute('PRAGMA integrity_check').fetchone()[0], 'ok')
        migrated = self.facts()
        self.assertIsNone(self.migrate())
        self.assertEqual(self.facts(), migrated)

    def test_failed_migration_rolls_back_the_promotion_repair_and_project_order(self):
        seed_withdrawn_promotions(self.c)
        before, schema = self.facts(), self.c.execute('SELECT * FROM sqlite_master').fetchall()
        apply = migration.apply
        def fail(c):
            apply(c)
            self.assertEqual(c.execute("SELECT count(*) FROM messages WHERE input_mode='followup' AND delivery_kind='withdrawn' AND steer_by IS NOT NULL").fetchone()[0], 0)
            raise ValueError('injected failure after repair')
        with patch.object(migration, 'apply', fail), self.assertRaisesRegex(ValueError, 'injected failure'):
            self.migrate()
        self.assertEqual(self.facts(), before)
        self.assertEqual(self.c.execute('SELECT * FROM sqlite_master').fetchall(), schema)
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 18)
        backups = list(self.path.glob('*.before-schema19-*.bak'))
        self.assertEqual(len(backups), 1)
        with contextlib.closing(sqlite3.connect(backups[0])) as saved:
            self.assertEqual(self.facts(saved), before)

    def test_requires_schema18(self):
        self.c.execute('PRAGMA user_version=17')
        self.c.commit()
        with self.assertRaisesRegex(ValueError, 'requires schema 18; found 17'):
            self.migrate()
        self.assertEqual(list(self.path.glob('*.before-schema19-*.bak')), [])


if __name__ == '__main__':
    unittest.main()
