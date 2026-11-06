import contextlib
import io
import sqlite3
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from migration_fixture import load_migration

migration = load_migration(17)
SCHEMA16 = (Path(__file__).parent / 'fixtures/messages-schema16.sql').read_text()
SCHEMA17 = (Path(__file__).parent / 'fixtures/messages-schema17.sql').read_text()


class InputModesMigrationTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.path = Path(self.directory.name)
        self.c = sqlite3.connect(self.path / 'ash.sqlite3')
        self.addCleanup(self.c.close)
        self.c.executescript('CREATE TABLE sessions(id TEXT PRIMARY KEY);' + SCHEMA16)
        self.c.execute('PRAGMA foreign_keys=ON')
        self.c.execute('PRAGMA user_version=16')
        self.c.execute("INSERT INTO sessions VALUES('s')")
        self.c.execute("INSERT INTO branches(id,session_id,request) VALUES('b','s','{}')")
        self.c.execute("INSERT INTO messages(id,session_id,branch_id,role,kind,queue_order,input_origin,delivery_kind,created_at) VALUES('u','s','b','user','normal',1,'{\"kind\":\"user\"}','queued','t')")
        self.c.execute("INSERT INTO messages(id,session_id,branch_id,role,kind,queue_order,input_origin,input_mode,delivery_kind,created_at) VALUES('v','s','b','user','normal',2,'{\"kind\":\"user\"}','passive','queued','t')")
        self.c.execute("INSERT INTO messages(id,session_id,branch_id,role,kind,depth,execution_kind,started_at,created_at) VALUES('e','s','b','assistant','normal',0,'running','t','t')")
        self.c.execute("INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES('p','e',0,'received','{\"kind\":\"received\",\"input_ids\":[\"v\"]}')")
        self.c.execute("UPDATE messages SET delivery_kind='consumed',delivery_by='e',delivery_part='p' WHERE id='v'")
        self.c.execute("INSERT INTO message_parts(id,message_id,position,kind,payload,provider) VALUES('text','e',1,'text','{\"kind\":\"text\",\"text\":\"historical output\"}','{\"protocol\":\"responses\",\"opaque\":\"preserved\"}')")
        self.c.execute("UPDATE branches SET provider_floor=3 WHERE id='b'")
        self.c.commit()

    def migrate(self, write=True):
        with contextlib.redirect_stdout(io.StringIO()):
            return migration.migrate(self.path, write)

    def facts(self, c=None):
        c = c or self.c
        return {table: c.execute(f'SELECT rowid,* FROM "{table}" ORDER BY rowid').fetchall()
                for table, in c.execute("SELECT name FROM sqlite_master WHERE type='table'")}

    def definitions(self, c):
        return [(kind, name, ' '.join(sql.split())) for kind, name, sql in c.execute(
            "SELECT type,name,sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY type,name")]

    def test_preserves_facts_rowids_receipts_and_backup(self):
        before = self.facts()
        columns = [row[1] for row in self.c.execute('PRAGMA table_info(messages)')]
        backup = self.migrate()
        old_messages = [dict(zip(['rowid', *columns], row)) for row in before['messages']]
        new_columns = [row[1] for row in self.c.execute('PRAGMA table_info(messages)')]
        new_messages = [dict(zip(['rowid', *new_columns], row)) for row in self.facts()['messages']]
        for old, new in zip(old_messages, new_messages):
            self.assertIsNone(new.pop('steer_by'))
            self.assertEqual(new.pop('input_mode'), {'active': 'steer', 'passive': 'inject'}[old.pop('input_mode')])
            self.assertEqual(new, old)
        rows = self.c.execute('SELECT rowid,id,input_mode,steer_by FROM messages ORDER BY rowid').fetchall()
        self.assertEqual(rows, [(1, 'u', 'steer', None), (2, 'v', 'inject', None), (3, 'e', 'steer', None)])
        for table in before.keys() - {'messages'}:
            self.assertEqual(self.facts()[table], before[table])
        self.assertEqual(self.c.execute("SELECT delivery_by,delivery_part FROM messages WHERE id='v'").fetchone(), ('e', 'p'))
        self.assertEqual(self.c.execute('PRAGMA foreign_key_check').fetchall(), [])
        with contextlib.closing(sqlite3.connect(backup)) as saved:
            self.assertEqual(self.facts(saved), before)
            self.assertEqual(saved.execute('PRAGMA user_version').fetchone()[0], 16)
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 17)
        self.assertIsNone(self.migrate())
        with self.assertRaises(sqlite3.IntegrityError):
            self.c.execute("UPDATE messages SET input_mode='inject' WHERE id='u'")

    def test_schema_matches_frozen_schema17(self):
        self.migrate()
        with contextlib.closing(sqlite3.connect(':memory:')) as expected:
            expected.executescript('CREATE TABLE sessions(id TEXT PRIMARY KEY);' + SCHEMA17)
            self.assertEqual(self.definitions(self.c), self.definitions(expected))

    def test_preview_and_failure_preserve_schema_and_facts(self):
        before, schema = self.facts(), self.definitions(self.c)
        self.assertIsNone(self.migrate(False))
        self.assertEqual((self.facts(), self.definitions(self.c)), (before, schema))
        apply = migration.apply
        def fail(c):
            apply(c)
            raise ValueError('injected failure')
        with patch.object(migration, 'apply', fail), self.assertRaisesRegex(ValueError, 'injected failure'):
            self.migrate()
        self.assertEqual((self.facts(), self.definitions(self.c)), (before, schema))
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 16)

    def test_running_ash_blocks_apply(self):
        import fcntl
        with (self.path / 'ash.lock').open('a') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with self.assertRaisesRegex(ValueError, 'Ash is running'):
                self.migrate()
        self.assertEqual(list(self.path.glob('*.before-schema17-*.bak')), [])


if __name__ == '__main__':
    unittest.main()
