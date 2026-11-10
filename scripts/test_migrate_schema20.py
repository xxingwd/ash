import contextlib
import io
import json
import sqlite3
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from migration_fixture import load_migration

migration = load_migration(20)
ROOT = Path(__file__).resolve().parent.parent


class ContextMigrationTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.path = Path(self.directory.name)
        self.c = sqlite3.connect(self.path / 'ash.sqlite3')
        self.addCleanup(self.c.close)
        self.c.executescript((ROOT / 'scripts/fixtures/app-schema18.sql').read_text()
                             + (ROOT / 'scripts/fixtures/messages-schema19.sql').read_text())
        load_migration(19).apply(self.c)
        self.c.execute('PRAGMA user_version=19')
        self.c.execute("INSERT INTO projects(id,directory,sort_order) VALUES('p','/old/cwd',0)")
        self.c.execute("INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at) VALUES('s','p','s','b','s','{}','t','t')")
        self.c.execute("INSERT INTO branches(id,session_id,request) VALUES('b','s','{}')")
        self.c.execute("INSERT INTO messages(id,session_id,branch_id,depth,role,kind,execution_kind,started_at,created_at) VALUES('m','s','b',0,'assistant','normal','running','t','t')")
        self.update = {'kind': 'instructions', 'files': [{'path': '/old/AGENTS.md', 'body': 'historical 中🙂'}]}
        bodies = [{'kind': 'context_baseline', 'values': [self.update]},
                  {'kind': 'context', 'update': self.update},
                  {'kind': 'image', 'media_type': 'image/png', 'alt': None}]
        for position, body in enumerate(bodies):
            self.c.execute('INSERT INTO message_parts(rowid,id,message_id,position,kind,payload) VALUES(?,?,\'m\',?,?,?)',
                           (position + 10, str(position), position, body['kind'], json.dumps(body)))
        self.c.execute("INSERT INTO part_images VALUES('2',0,?,'image/png')", (b'original bytes',))
        self.c.execute("UPDATE messages SET execution_kind='finished',finished_at='t',result='{}' WHERE id='m'")
        self.c.commit()

    def migrate(self, write=True):
        with contextlib.redirect_stdout(io.StringIO()):
            return migration.migrate(self.path, write)

    def facts(self):
        return {table: self.c.execute(f'SELECT rowid,* FROM "{table}" ORDER BY rowid').fetchall()
                for table, in self.c.execute("SELECT name FROM sqlite_master WHERE type='table'")}

    def test_conversion_preserves_facts_images_rowids_guards_and_backup(self):
        before = self.facts()
        backup = self.migrate()
        after = self.facts()
        for table in before:
            if table != 'message_parts':
                self.assertEqual(after[table], before[table])
        for old, new in zip(before['message_parts'], after['message_parts']):
            self.assertEqual(old[:5], new[:5])
            self.assertEqual(old[6:], new[6:])
        baseline = json.loads(after['message_parts'][0][5])
        self.assertEqual(baseline['values'][0]['update'], self.update)
        self.assertIn('historical 中🙂', baseline['system'])
        self.assertIn('unknown', baseline['system'])
        self.assertNotIn('current_date', baseline['system'])
        self.assertEqual(json.loads(after['message_parts'][1][5])['update']['update'], self.update)
        self.assertEqual(after['message_parts'][2], before['message_parts'][2])
        self.assertEqual(after['message_parts'][-1][4], 'continuation_reset')
        self.assertEqual(self.c.execute('PRAGMA foreign_key_check').fetchall(), [])
        self.assertEqual(self.c.execute('PRAGMA integrity_check').fetchone()[0], 'ok')
        self.assertEqual(backup.stat().st_mode & 0o777, 0o600)
        with sqlite3.connect(backup) as c:
            self.assertEqual(c.execute('SELECT rowid,* FROM message_parts ORDER BY rowid').fetchall(), before['message_parts'])
            self.assertEqual(c.execute('PRAGMA user_version').fetchone()[0], 19)
        with self.assertRaisesRegex(sqlite3.IntegrityError, 'immutable'):
            self.c.execute("UPDATE message_parts SET payload='{}' WHERE id='0'")
        self.c.rollback()
        self.assertIsNone(self.migrate())
        self.assertEqual(self.facts(), after)

    def test_preview_does_not_write(self):
        before = self.facts()
        self.migrate(False)
        self.assertEqual(self.facts(), before)
        self.assertEqual(list(self.path.glob('*.bak')), [])

    def test_failure_rolls_back_schema_and_data(self):
        before = self.facts()
        schema = self.c.execute('SELECT * FROM sqlite_master').fetchall()
        original = migration.apply
        def fail(c):
            original(c)
            raise ValueError('injected')
        with patch.object(migration, 'apply', fail), self.assertRaisesRegex(ValueError, 'injected'):
            self.migrate()
        self.assertEqual(self.facts(), before)
        self.assertEqual(self.c.execute('SELECT * FROM sqlite_master').fetchall(), schema)
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 19)

    def test_running_ash_blocks_apply(self):
        import fcntl
        with (self.path / 'ash.lock').open('a') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with self.assertRaisesRegex(ValueError, 'Ash is running'):
                self.migrate()
