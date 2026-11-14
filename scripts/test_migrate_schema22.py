import contextlib
import io
import json
import sqlite3
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from migration_fixture import load_migration
from test_migrate_schema21 import APP_SCHEMA, MESSAGES_SCHEMA

migration = load_migration(22)


class BotModelMigrationTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.path = Path(self.directory.name)
        self.c = sqlite3.connect(self.path / 'ash.sqlite3')
        self.addCleanup(self.c.close)
        self.c.executescript(APP_SCHEMA + MESSAGES_SCHEMA + migration.BOTS_SCHEMA21)
        self.c.execute('PRAGMA foreign_keys=ON')
        self.c.execute('PRAGMA user_version=21')
        self.c.execute("INSERT INTO projects(id,directory,sort_order) VALUES('p','/frozen',7)")
        self.c.execute("INSERT INTO preferences VALUES('model','p/default')")
        for name, initial in [('one', None), ('two', 'p/creation')]:
            config = json.dumps({'model': f'p/current-{name}', 'instructions': 'frozen 中🙂'})
            spec = json.dumps({'config': {'model': initial}, 'id': name})
            self.c.execute(
                "INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at) "
                "VALUES(?,'p',?,?,?,?,'t','t')", (name, name, name + '-b', name, config))
            self.c.execute("INSERT INTO branches(id,session_id,request) VALUES(?,?,'{}')", (name + '-b', name))
            self.c.execute("INSERT INTO bots VALUES(?,1,?)", (name, spec))
        self.c.execute(
            "INSERT INTO messages(id,session_id,branch_id,role,kind,queue_order,input_origin,input_mode,delivery_kind,created_at) "
            "VALUES('u','one','one-b','user','normal',1,'{\"kind\":\"user\"}','followup','queued','t')")
        self.c.execute(
            "INSERT INTO message_parts(id,message_id,position,kind,payload) "
            "VALUES('image','u',0,'image','{\"kind\":\"image\",\"media_type\":\"image/png\"}')")
        self.c.execute("INSERT INTO part_images VALUES('image',0,?,'image/png')", (b'frozen image',))
        self.c.execute("INSERT INTO channels VALUES('c','one','{}',1)")
        self.c.execute("INSERT INTO channel_inputs VALUES('u','c','event','sender','chat','frozen capability')")
        self.c.execute("INSERT INTO channel_deliveries VALUES('d','c','u','event','chat','frozen capability',1,'reply','unknown',2,NULL,'ambiguous','t','t')")
        self.c.execute("INSERT INTO channel_cursors VALUES('account','cursor')")
        self.c.commit()

    def migrate(self, write=True):
        with contextlib.redirect_stdout(io.StringIO()):
            return migration.migrate(self.path, write)

    def facts(self, c=None):
        c = c or self.c
        return {table: c.execute(f'SELECT rowid,* FROM "{table}" ORDER BY rowid').fetchall()
                for table, in c.execute("SELECT name FROM sqlite_master WHERE type='table'")}

    def objects(self):
        return self.c.execute('SELECT type,name,sql FROM sqlite_master ORDER BY type,name').fetchall()

    def test_backfills_current_models_without_rewriting_other_facts_or_creation_identity(self):
        before = self.facts()
        backup = self.migrate()
        after = self.facts()
        for table in before:
            if table == 'bots':
                self.assertEqual([row[:-1] for row in after[table]], before[table])
                self.assertEqual([row[-1] for row in after[table]], ['p/current-one', 'p/current-two'])
            else:
                self.assertEqual(after[table], before[table], table)
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 22)
        self.assertEqual(self.c.execute('PRAGMA foreign_key_check').fetchall(), [])
        self.assertEqual(self.c.execute('PRAGMA integrity_check').fetchone()[0], 'ok')
        self.assertEqual(backup.stat().st_mode & 0o777, 0o600)
        with contextlib.closing(sqlite3.connect(backup)) as saved:
            self.assertEqual(self.facts(saved), before)
            self.assertEqual(saved.execute('PRAGMA user_version').fetchone()[0], 21)
        backups = list(self.path.glob('*.bak'))
        self.assertIsNone(self.migrate())
        self.assertEqual(self.facts(), after)
        self.assertEqual(list(self.path.glob('*.bak')), backups)

    def test_preview_validates_without_writes(self):
        facts, objects = self.facts(), self.objects()
        self.assertIsNone(self.migrate(False))
        self.assertEqual(self.facts(), facts)
        self.assertEqual(self.objects(), objects)
        self.assertEqual(list(self.path.glob('*.bak')), [])

    def test_failure_rolls_back_column_backfill_and_version(self):
        facts, objects = self.facts(), self.objects()
        original = migration.apply
        def fail(c):
            original(c)
            raise ValueError('injected failure')
        with patch.object(migration, 'apply', fail), self.assertRaisesRegex(ValueError, 'injected failure'):
            self.migrate()
        self.assertEqual(self.facts(), facts)
        self.assertEqual(self.objects(), objects)
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 21)

    def test_rejects_wrong_bot_shape_even_in_preview(self):
        self.c.execute('ALTER TABLE bots ADD COLUMN obsolete TEXT')
        self.c.commit()
        facts, objects = self.facts(), self.objects()
        for write in [False, True]:
            with self.assertRaisesRegex(ValueError, 'unexpected bots shape'):
                self.migrate(write)
        self.assertEqual(self.facts(), facts)
        self.assertEqual(self.objects(), objects)
        self.assertEqual(list(self.path.glob('*.bak')), [])

    def test_rejects_missing_current_model_instead_of_guessing_from_creation_spec(self):
        self.c.execute("UPDATE sessions SET config='{}' WHERE id='one'")
        self.c.commit()
        facts = self.facts()
        with self.assertRaisesRegex(ValueError, 'no valid current session model'):
            self.migrate()
        self.assertEqual(self.facts(), facts)
        self.assertEqual(list(self.path.glob('*.bak')), [])

    def test_rejects_old_versions_including_heterogeneous_twenty(self):
        for version in [19, 20, 23]:
            self.c.execute(f'PRAGMA user_version={version}')
            self.c.commit()
            facts, objects = self.facts(), self.objects()
            with self.assertRaisesRegex(ValueError, f'requires schema 21; found {version}'):
                self.migrate()
            self.assertEqual(self.facts(), facts)
            self.assertEqual(self.objects(), objects)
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
