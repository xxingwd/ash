import contextlib
import io
import sqlite3
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from migration import encode
from migration_fixture import load_migration

migration = load_migration(18)
SCHEMA17 = (Path(__file__).parent / 'fixtures/messages-schema17.sql').read_text()
RUNTIME = Path(__file__).parent.parent / 'crates/ash-app/src/storage/messages.sql'


class DerivedMessageColumnsRetirementTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.path = Path(self.directory.name)
        self.c = sqlite3.connect(self.path / 'ash.sqlite3')
        self.addCleanup(self.c.close)
        self.c.executescript('CREATE TABLE sessions(id TEXT PRIMARY KEY);' + SCHEMA17)
        self.c.execute('PRAGMA foreign_keys=ON')
        self.c.execute('PRAGMA user_version=17')
        self.c.execute("INSERT INTO sessions VALUES('s')")
        self.c.execute("INSERT INTO branches(id,session_id,request) VALUES('b','s','{}')")
        self.input('user', 1, {'kind': 'user'})
        self.c.execute("INSERT INTO messages(id,session_id,branch_id,role,kind,depth,execution_kind,started_at,created_at) VALUES('e','s','b','assistant','normal',0,'running','t','t')")
        ref = {'session_id': 's', 'message_id': 'e', 'part_id': None}
        self.input('agent', 2, {'kind': 'agent', 'source': {**ref, 'part_id': 'tool'}}, mode='steer')
        self.input('notice', 3, {'kind': 'agent_finished', 'execution': ref, 'result': {'kind': 'yielded'}}, mode='inject')
        self.input('cancel', 4, {'kind': 'request_cancelled', 'request': ref}, mode='inject')
        self.c.execute("UPDATE messages SET rowid=100 WHERE id='notice'")
        self.part('receipt', 0, 'received', {'kind': 'received', 'input_ids': ['notice']})
        self.c.execute("UPDATE messages SET delivery_kind='consumed',delivery_by='e',delivery_part='receipt' WHERE id='notice'")
        self.c.execute("UPDATE messages SET steer_by='e' WHERE id='user'")
        self.part('tool', 1, 'tool', {'kind': 'tool', 'progress': {'kind': 'finished'}},
                  input_payload='{"command":"private argument"}', result_payload='{"Ok":{"text":"private result"}}')
        self.c.execute("INSERT INTO part_images VALUES('tool',0,?,'image/png')", (b'private image',))
        self.part('baseline', 2, 'context_baseline', {'kind': 'context_baseline', 'values': []})
        self.part('summary', 3, 'summary', {'kind': 'summary'}, covered_through='e')
        self.c.execute("UPDATE messages SET execution_kind='finished',finished_at='t',result=?,input_tokens=5,output_tokens=7,generation_ms=11 WHERE id='e'",
                       (encode({'kind': 'yielded'}),))
        self.c.execute("UPDATE branches SET head_message_id='e',provider_floor=0 WHERE id='b'")
        self.c.execute("INSERT INTO branches(id,session_id,fork_message_id,head_message_id,request,provider_floor) VALUES('fork','s','e','e','{\"kind\":\"fork\"}',0)")
        self.c.execute("INSERT INTO agent_creations VALUES('s','other','source-tool','agent','{}')")
        self.c.commit()

    def input(self, message, order, origin, mode='followup'):
        field = migration.SOURCE_FIELDS.get(origin['kind'])
        source = encode(origin[field]) if field is not None else None
        self.c.execute("INSERT INTO messages(id,session_id,branch_id,role,kind,queue_order,input_origin,source,input_mode,delivery_kind,created_at,public_bytes) VALUES(?,'s','b','user','normal',?,?,?,?, 'queued','t',999999)",
                       (message, order, encode(origin), source, mode))

    def part(self, part, position, kind, payload, input_payload=None, result_payload=None, covered_through=None):
        self.c.execute("INSERT INTO message_parts(id,message_id,position,kind,payload,provider,input_payload,result_payload,covered_through) VALUES(?,'e',?,?,?,'{\"opaque\":\"preserved\"}',?,?,?)",
                       (part, position, kind, encode(payload), input_payload, result_payload, covered_through))

    def migrate(self, write=True):
        with contextlib.redirect_stdout(io.StringIO()):
            return migration.migrate(self.path, write)

    def facts(self, c=None, omit_derived=False):
        c = c or self.c
        result = {}
        for table, in c.execute("SELECT name FROM sqlite_master WHERE type='table'"):
            columns = [row[1] for row in c.execute(f'PRAGMA table_info("{table}")')
                       if not (omit_derived and table == 'messages' and row[1] in ('source', 'public_bytes'))]
            names = ','.join(f'"{name}"' for name in columns)
            result[table] = c.execute(f'SELECT rowid,{names} FROM "{table}" ORDER BY rowid').fetchall()
        return result

    def definitions(self, c=None):
        c = c or self.c
        return [(kind, name, ' '.join(sql.split())) for kind, name, sql in c.execute(
            "SELECT type,name,sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY type,name")]

    def test_preserves_all_facts_rowids_relationships_and_backup(self):
        original, facts = self.facts(), self.facts(omit_derived=True)
        backup = self.migrate()
        self.assertEqual(self.facts(), facts)
        columns = {row[1] for row in self.c.execute('PRAGMA table_info(messages)')}
        self.assertTrue({'source', 'public_bytes'}.isdisjoint(columns))
        self.assertEqual(self.c.execute("SELECT name FROM sqlite_master WHERE name='messages_source'").fetchall(), [])
        self.assertEqual(self.c.execute('PRAGMA foreign_key_check').fetchall(), [])
        self.assertEqual(self.c.execute('PRAGMA integrity_check').fetchone()[0], 'ok')
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 18)
        with contextlib.closing(sqlite3.connect(backup)) as saved:
            self.assertEqual(self.facts(saved), original)
            self.assertEqual(saved.execute('PRAGMA user_version').fetchone()[0], 17)
        self.assertEqual(backup.stat().st_mode & 0o777, 0o600)
        self.assertIsNone(self.migrate())
        with self.assertRaisesRegex(sqlite3.IntegrityError, 'immutable'):
            self.c.execute("UPDATE messages SET input_origin='{\"kind\":\"user\"}' WHERE id='agent'")
        with self.assertRaisesRegex(sqlite3.IntegrityError, 'immutable'):
            self.c.execute("UPDATE messages SET result='{}' WHERE id='e'")
        with self.assertRaisesRegex(sqlite3.IntegrityError, 'immutable'):
            self.c.execute("UPDATE message_parts SET payload='{}' WHERE id='tool'")

    def test_schema_matches_runtime(self):
        self.migrate()
        with contextlib.closing(sqlite3.connect(':memory:')) as expected:
            expected.executescript('CREATE TABLE sessions(id TEXT PRIMARY KEY);' + RUNTIME.read_text())
            self.assertEqual(self.definitions(), self.definitions(expected))

    def test_accepts_the_older_equivalent_schema17_queue_index_name(self):
        self.c.execute('DROP INDEX messages_startable_queue')
        self.c.execute("CREATE INDEX messages_active_queue ON messages(branch_id,queue_order) WHERE delivery_kind='queued' AND input_mode IN ('followup','steer')")
        self.c.commit()
        self.migrate()
        with contextlib.closing(sqlite3.connect(':memory:')) as expected:
            expected.executescript('CREATE TABLE sessions(id TEXT PRIMARY KEY);' + RUNTIME.read_text())
            self.assertEqual(self.definitions(), self.definitions(expected))

    def test_preview_and_failure_preserve_schema_facts_and_version(self):
        facts, schema = self.facts(), self.definitions()
        self.assertIsNone(self.migrate(False))
        self.assertEqual((self.facts(), self.definitions()), (facts, schema))
        self.assertEqual(list(self.path.glob('*.before-schema18-*.bak')), [])
        apply = migration.apply
        def fail(c):
            apply(c)
            raise ValueError('injected failure')
        with patch.object(migration, 'apply', fail), self.assertRaisesRegex(ValueError, 'injected failure'):
            self.migrate()
        self.assertEqual((self.facts(), self.definitions()), (facts, schema))
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 17)

    def test_disagreeing_duplicate_source_is_not_discarded(self):
        self.c.execute('DROP TRIGGER message_identity_update')
        self.c.execute("UPDATE messages SET source='{}' WHERE id='agent'")
        self.c.commit()
        before = self.facts()
        with self.assertRaisesRegex(ValueError, 'source and input_origin disagree'):
            self.migrate()
        self.assertEqual(self.facts(), before)
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 17)

    def test_running_ash_blocks_apply(self):
        import fcntl
        with (self.path / 'ash.lock').open('a') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with self.assertRaisesRegex(ValueError, 'Ash is running'):
                self.migrate()
        self.assertEqual(list(self.path.glob('*.before-schema18-*.bak')), [])

    def test_full_historical_upgrade_chain_reaches_schema18(self):
        from migration_fixture import MigrationFixture
        fixture = MigrationFixture()
        fixture.addCleanup = self.addCleanup
        fixture.setUp()
        with contextlib.redirect_stdout(io.StringIO()):
            for version in range(11, 19):
                load_migration(version).migrate(fixture.path, True)
        self.assertEqual(fixture.connection.execute('PRAGMA user_version').fetchone()[0], 18)
        self.assertEqual(fixture.connection.execute("SELECT id FROM messages").fetchall(), [('m',)])
        self.assertEqual(fixture.connection.execute('PRAGMA foreign_key_check').fetchall(), [])


if __name__ == '__main__':
    unittest.main()
