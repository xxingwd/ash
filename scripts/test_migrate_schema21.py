import contextlib
import io
import json
import sqlite3
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from migration_fixture import load_migration

migration = load_migration(21)
ROOT = Path(__file__).resolve().parent.parent
APP_SCHEMA = (ROOT / 'scripts/fixtures/app-schema18.sql').read_text().replace(
    'CHECK(archived IN(0,1)));',
    'CHECK(archived IN(0,1)),sort_order INTEGER NOT NULL DEFAULT 0);',
    1,
)
MESSAGES_SCHEMA = (ROOT / 'crates/ash-app/src/storage/messages.sql').read_text()
BOT_TABLES = {'bots', 'channels', 'channel_inputs', 'bot_tasks',
              'channel_deliveries', 'channel_cursors'}


class BotSchemaMigrationTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.path = Path(self.directory.name)
        self.c = sqlite3.connect(self.path / 'ash.sqlite3')
        self.addCleanup(self.c.close)
        self.c.executescript(APP_SCHEMA + MESSAGES_SCHEMA)
        self.c.execute('PRAGMA foreign_keys=ON')
        self.c.execute('PRAGMA user_version=20')
        self.c.execute("INSERT INTO projects(id,directory,name,sort_order) VALUES('p','/old/cwd','old',0)")
        self.c.execute("INSERT INTO preferences VALUES('model','provider/model')")
        self.c.execute(
            "INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,title,config,created_at,updated_at) "
            "VALUES('s','p','s','b','root','Frozen title','{}','t','t')")
        self.c.execute("INSERT INTO branches(id,session_id,request) VALUES('b','s','{}')")
        self.c.execute(
            "INSERT INTO messages(id,session_id,branch_id,depth,role,kind,execution_kind,started_at,created_at) "
            "VALUES('m','s','b',0,'assistant','normal','running','t','t')")
        self.baseline_record = {
            'update': {'kind': 'instructions', 'files': [
                {'path': '/old/AGENTS.md', 'body': 'historical 中🙂'}]},
            'text': 'historical 中🙂',
            'model_text': '<context_update kind="instructions">\nhistorical 中🙂\n</context_update>',
        }
        self.context_record = {
            'update': {'kind': 'section', 'source': 'skill', 'key': 'review',
                       'text': 'frozen section'},
            'text': 'frozen section',
            'model_text': '<context_update kind="section" source="skill" key="review">\n'
                          'frozen section\n</context_update>',
        }
        self.baseline = {'kind': 'context_baseline', 'values': [self.baseline_record],
                         'system': 'frozen system'}
        self.context = {'kind': 'context', 'update': self.context_record}
        bodies = [('context_baseline', self.baseline), ('context', self.context),
                  ('text', {'kind': 'text', 'text': 'answer'}),
                  ('image', {'kind': 'image', 'media_type': 'image/png', 'data': [],
                             'alt': None}),
                  ('response_end', {'kind': 'response_end'}),
                  ('continuation_reset', {'kind': 'continuation_reset'})]
        for position, (kind, body) in enumerate(bodies):
            self.c.execute(
                "INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?,?,?,?,?)",
                (f'part-{position}', 'm', position, kind, json.dumps(body)),
            )
        self.c.execute(
            "INSERT INTO part_images VALUES('part-3',0,?,'image/png')", (b'preserved image',))
        self.c.execute(
            "UPDATE messages SET execution_kind='finished',finished_at='t',result='{}' WHERE id='m'")
        self.c.execute(
            "INSERT INTO messages(id,session_id,branch_id,role,kind,queue_order,input_origin,input_mode,delivery_kind,created_at) "
            "VALUES('u','s','b','user','normal',1,'{\"kind\":\"user\"}','followup','queued','t')")
        self.c.execute(
            "INSERT INTO message_parts(id,message_id,position,kind,payload) "
            "VALUES('input-image','u',0,'image',?)",
            (json.dumps({'kind': 'image', 'media_type': 'image/png', 'alt': None}),))
        self.c.execute("INSERT INTO part_images VALUES('input-image',0,?,'image/png')", (b'queued image',))
        self.c.commit()

    def migrate(self, write=True):
        with contextlib.redirect_stdout(io.StringIO()):
            return migration.migrate(self.path, write)

    def facts(self, c=None):
        c = c or self.c
        result = {}
        for table, in c.execute("SELECT name FROM sqlite_master WHERE type='table'"):
            result[table] = c.execute(f'SELECT rowid,* FROM "{table}" ORDER BY rowid').fetchall()
        return result

    def objects(self, c=None):
        c = c or self.c
        return {(kind, name): sql for kind, name, sql in c.execute(
            "SELECT type,name,sql FROM sqlite_master")}

    def assert_unchanged(self, facts, objects):
        self.assertEqual(self.facts(), facts)
        self.assertEqual(self.objects(), objects)

    def test_preserves_web_schema_20_facts_and_context_with_backup(self):
        before, objects = self.facts(), self.objects()
        backup = self.migrate()
        after = self.facts()
        for table in before:
            self.assertEqual(after[table], before[table])
        self.assertTrue(BOT_TABLES <= set(after))
        for table in BOT_TABLES:
            self.assertEqual(after[table], [])
        self.assertTrue(all(self.objects()[key] == sql for key, sql in objects.items()))
        baseline_loaded = json.loads(self.c.execute(
            "SELECT payload FROM message_parts WHERE id='part-0'").fetchone()[0])
        self.assertEqual(baseline_loaded, self.baseline)
        context_loaded = json.loads(self.c.execute(
            "SELECT payload FROM message_parts WHERE id='part-1'").fetchone()[0])
        self.assertEqual(context_loaded, self.context)
        decoded_record = json.loads(self.c.execute(
            "SELECT payload FROM message_parts WHERE id='part-0'").fetchone()[0])['values'][0]
        self.assertEqual(decoded_record['update'], self.baseline_record['update'])
        decoded_context = json.loads(self.c.execute(
            "SELECT payload FROM message_parts WHERE id='part-1'").fetchone()[0])['update']
        self.assertEqual(decoded_context['update'], self.context_record['update'])
        self.assertEqual(self.c.execute(
            "SELECT data FROM part_images WHERE part_id='part-3'").fetchone()[0], b'preserved image')
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 21)
        self.assertEqual(self.c.execute('PRAGMA foreign_key_check').fetchall(), [])
        self.assertEqual(self.c.execute('PRAGMA integrity_check').fetchone()[0], 'ok')
        self.assertEqual(backup.stat().st_mode & 0o777, 0o600)
        with contextlib.closing(sqlite3.connect(backup)) as saved:
            self.assertEqual(self.facts(saved), before)
            self.assertEqual(saved.execute('PRAGMA user_version').fetchone()[0], 20)
        backups = list(self.path.glob('*.bak'))
        self.c.close()
        self.c = sqlite3.connect(self.path / 'ash.sqlite3')
        self.assertEqual(self.migrate(), None)
        self.assertEqual(self.facts(), after)
        self.assertEqual(list(self.path.glob('*.bak')), backups)

    def test_preview_does_not_write(self):
        facts, objects = self.facts(), self.objects()
        self.assertIsNone(self.migrate(False))
        self.assert_unchanged(facts, objects)
        self.assertEqual(list(self.path.glob('*.bak')), [])

    def test_rejects_bot_worktree_schema_twenty_before_backup(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory)
            c = sqlite3.connect(path / 'ash.sqlite3')
            c.executescript(
                "CREATE TABLE projects(id TEXT PRIMARY KEY,directory TEXT NOT NULL UNIQUE,name TEXT,"
                "archived INTEGER NOT NULL DEFAULT 0 CHECK(archived IN(0,1)));"
                "CREATE TABLE message_parts(id TEXT PRIMARY KEY,kind TEXT NOT NULL CHECK(kind IN ('context_baseline','received')));"
                "CREATE TABLE sessions(id TEXT PRIMARY KEY);"
                "CREATE TABLE bots(session_id TEXT PRIMARY KEY);"
                "INSERT INTO bots VALUES('s');"
                "PRAGMA user_version=20;")
            c.commit()
            before = c.execute("SELECT name,sql FROM sqlite_master ORDER BY name").fetchall()
            c.close()
            with self.assertRaisesRegex(ValueError, 'Bot-worktree schema 20'):
                with contextlib.redirect_stdout(io.StringIO()):
                    migration.migrate(path)
            with contextlib.closing(sqlite3.connect(path / 'ash.sqlite3')) as c:
                self.assertEqual(c.execute("SELECT name,sql FROM sqlite_master ORDER BY name").fetchall(), before)
                self.assertEqual(c.execute('PRAGMA user_version').fetchone()[0], 20)
            self.assertEqual(list(path.glob('*.bak')), [])

    def test_rejects_other_versions_without_writing(self):
        facts = self.facts()
        self.c.execute('PRAGMA user_version=19')
        self.c.commit()
        with self.assertRaisesRegex(ValueError, 'requires schema 20; found 19'):
            self.migrate()
        self.assert_unchanged(facts, self.objects())
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 19)
        self.assertEqual(list(self.path.glob('*.bak')), [])

    def test_failure_rolls_back_tables_and_version(self):
        facts, objects = self.facts(), self.objects()
        original = migration.apply
        def fail(c):
            original(c)
            raise ValueError('injected failure')
        with patch.object(migration, 'apply', fail), self.assertRaisesRegex(ValueError, 'injected failure'):
            self.migrate()
        self.assert_unchanged(facts, objects)
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 20)

    def test_running_ash_blocks_apply(self):
        import fcntl
        with (self.path / 'ash.lock').open('a') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with self.assertRaisesRegex(ValueError, 'Ash is running'):
                self.migrate()
        self.assertEqual(list(self.path.glob('*.bak')), [])


if __name__ == '__main__':
    unittest.main()
