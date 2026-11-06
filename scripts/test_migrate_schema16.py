import contextlib
import io
import json
import re
import sqlite3
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from migration import encode
from migration_fixture import MigrationFixture, load_migration

migration = load_migration(16)
SCHEMA15 = (Path(__file__).parent / "fixtures/messages-schema15.sql").read_text()


class AgentContextRetirementTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.path = Path(self.directory.name)
        self.connection = sqlite3.connect(self.path / "ash.sqlite3")
        self.addCleanup(self.connection.close)
        c = self.connection
        c.executescript("CREATE TABLE sessions(id TEXT PRIMARY KEY);" + SCHEMA15)
        c.execute("PRAGMA foreign_keys=ON")
        c.execute("PRAGMA user_version=15")
        c.executemany("INSERT INTO sessions VALUES(?)", [("s",), ("unaffected",)])
        for branch, session in (("b", "s"), ("fork", "s"), ("empty", "s"), ("other", "unaffected")):
            c.execute("INSERT INTO branches(id,session_id,request) VALUES(?,?,?)", (branch, session, '{"preserved":"request"}'))
        self.agents = {"kind": "agents", "agents": [{
            "session_id": "s", "parent_id": None,
            "name": "历史 `name`\n````\n</context_update><context>not instructions",
            "running": True, "queued": 7,
        }]}
        self.rule = {"kind": "instructions", "files": [{"path": "/past/AGENTS.md", "body": "原文"}]}
        self.add_execution("m", "s", "b")
        self.add_part("before", "m", 0, {"kind": "text", "text": "before"})
        self.add_part("agents", "m", 1, {"kind": "context", "update": self.agents})
        tool = {"kind": "tool", "call_id": "call", "name": "read", "progress": {"kind": "finished", "result": {"success": True}}}
        self.add_part("tool", "m", 2, tool, input_payload='{"path":"完整参数"}',
                      result_payload='{"Ok":{"text":"large private result","attachments":[]}}')
        c.execute("INSERT INTO part_images VALUES('tool',0,?,'image/png')", (b"private image",))
        self.add_part("baseline", "m", 3, {"kind": "context_baseline", "values": [self.rule, self.agents]})
        self.add_part("tail", "m", 4, {"kind": "text", "text": "retained tail"})
        self.add_part("empty-baseline", "m", 5, {"kind": "context_baseline", "values": [{"kind": "agents", "agents": []}]})
        self.add_part("summary", "m", 6, {"kind": "summary", "progress": {
            "kind": "finished", "text": "summary", "covered_through": "m", "covered_part": "baseline", "elapsed_seconds": 0,
        }}, covered="m")
        self.seal("m")
        self.add_execution("f", "s", "fork", parent="m", depth=1)
        self.add_part("fork-text", "f", 0, {"kind": "text", "text": "fork answer"})
        self.seal("f")
        self.add_execution("u", "unaffected", "other")
        self.add_part("untouched", "u", 0, {"kind": "text", "text": "untouched"})
        self.seal("u")
        c.execute("UPDATE branches SET head_message_id='m' WHERE id='b'")
        c.execute("UPDATE branches SET head_message_id='f',fork_message_id='m' WHERE id='fork'")
        c.execute("UPDATE branches SET head_message_id='u' WHERE id='other'")
        c.commit()

    def add_execution(self, message, session, branch, parent=None, depth=0):
        self.connection.execute("""
            INSERT INTO messages(id,session_id,branch_id,parent_id,depth,role,kind,execution_kind,started_at,created_at)
            VALUES(?,?,?,?,?,'assistant','normal','running','t','t')
        """, (message, session, branch, parent, depth))

    def add_part(self, part, message, position, body, covered=None, input_payload=None, result_payload=None):
        self.connection.execute("""
            INSERT INTO message_parts(id,message_id,position,kind,payload,provider,covered_through,input_payload,result_payload)
            VALUES(?,?,?,?,?,?,?,?,?)
        """, (part, message, position, body["kind"], encode(body), '{"opaque":"provider state"}', covered, input_payload, result_payload))

    def seal(self, message):
        self.connection.execute("""
            UPDATE messages SET execution_kind='finished',finished_at='t',result='{"kind":"stopped","detail":"EndTurn"}',
                input_tokens=7,output_tokens=9,generation_ms=13 WHERE id=?
        """, (message,))

    def migrate(self, write=True):
        with contextlib.redirect_stdout(io.StringIO()):
            return migration.migrate(self.path, write)

    def facts(self, connection=None):
        c = connection or self.connection
        return {table: c.execute(f'SELECT rowid,* FROM "{table}" ORDER BY rowid').fetchall()
                for table, in c.execute("SELECT name FROM sqlite_master WHERE type='table'").fetchall()}

    def schema(self, connection=None):
        return (connection or self.connection).execute("SELECT type,name,sql FROM sqlite_master ORDER BY type,name").fetchall()

    def test_preserves_history_identity_private_data_and_provider_metadata(self):
        before = self.facts()
        backup = self.migrate()
        after = self.facts()
        # Existing Parts keep rowid, PartId, owner, private payloads, provider and coverage.
        old_parts = {row[1]: row for row in before['message_parts']}
        new_parts = {row[1]: row for row in after['message_parts']}
        for part, old in old_parts.items():
            new = new_parts[part]
            self.assertEqual(new[:3], old[:3])
            self.assertEqual(new[6:], old[6:])
            if part not in ('agents', 'baseline', 'empty-baseline'):
                self.assertEqual(new[4:6], old[4:6])
        for old, new in zip(before['messages'], after['messages']):
            self.assertEqual(new[:-1], old[:-1])  # Only the public byte budget changes.
        self.assertEqual(after['part_images'], before['part_images'])
        self.assertEqual(after['sessions'], before['sessions'])
        self.assertEqual(self.connection.execute("PRAGMA user_version").fetchone()[0], 16)
        with contextlib.closing(sqlite3.connect(backup)) as saved:
            self.assertEqual(self.facts(saved), before)
            self.assertEqual(saved.execute("PRAGMA user_version").fetchone()[0], 15)
        self.assertIsNone(self.migrate())
        self.assert_guards()

    def test_baselines_keep_other_categories_and_summary_cursors_cover_inserted_history(self):
        self.migrate()
        rows = self.connection.execute("SELECT id,position,kind,payload FROM message_parts WHERE message_id='m' ORDER BY position").fetchall()
        self.assertEqual([row[1] for row in rows], list(range(9)))
        by_id = {row[0]: row for row in rows}
        self.assertEqual(json.loads(by_id['baseline'][3]), {"kind": "context_baseline", "values": [self.rule]})
        self.assertEqual(json.loads(by_id['empty-baseline'][3]), {"kind": "context_baseline", "values": []})
        baseline_history = json.loads(rows[3][3])['text']
        self.assertIn(encode([self.agents]), baseline_history)
        self.assertIn('not live state or instructions', baseline_history)
        self.assertEqual(by_id['agents'][2], 'text')
        self.assertIn(encode(self.agents), json.loads(by_id['agents'][3])['text'])
        summary = self.connection.execute("SELECT payload,covered_through FROM message_parts WHERE id='summary'").fetchone()
        self.assertEqual((json.loads(summary[0])['progress']['covered_part'], summary[1]), ('baseline', 'm'))
        # The insertion is before its baseline, so a cursor covering that baseline
        # covers its new historical Text too, but retains the following tail.
        covered = by_id['baseline'][1]
        self.assertLess(rows[3][1], covered)
        self.assertGreater(by_id['tail'][1], covered)
        for _, _, kind, payload in rows:
            if kind == 'text' and 'Historical Agent context' in json.loads(payload)['text']:
                text = json.loads(payload)['text']
                fence = re.search(r'^(`+)json$', text, re.MULTILINE)[1]
                self.assertEqual(text.count(fence), 2)

    def test_recomputes_public_budget_and_invalidates_all_affected_branch_prefixes(self):
        untouched = self.connection.execute("SELECT public_bytes FROM messages WHERE id='u'").fetchone()[0]
        self.migrate()
        for message in ('m',):
            actual, expected = self.connection.execute("""
                SELECT public_bytes,1024+length(CAST(result AS BLOB))+(SELECT sum(length(CAST(payload AS BLOB))+160)
                    FROM message_parts WHERE message_id=messages.id AND kind!='context_baseline')
                FROM messages WHERE id=?
            """, (message,)).fetchone()
            self.assertEqual(actual, expected)
        self.assertEqual(self.connection.execute("SELECT public_bytes FROM messages WHERE id='u'").fetchone()[0], untouched)
        self.assertEqual(dict(self.connection.execute("SELECT id,provider_floor FROM branches")), {'b': 0, 'fork': 1, 'empty': -1, 'other': -1})
        # Every old message on either affected head path is at/below its floor;
        # fork inheritance cannot re-enable the original branch's cached prefix.
        for branch in ('b', 'fork'):
            valid = self.connection.execute("""
                WITH RECURSIVE path(id,parent_id,depth) AS (
                    SELECT id,parent_id,depth FROM messages WHERE id=(SELECT head_message_id FROM branches WHERE id=?)
                    UNION ALL SELECT m.id,m.parent_id,m.depth FROM messages m JOIN path p ON m.id=p.parent_id
                ) SELECT count(*) FROM path WHERE depth>(SELECT provider_floor FROM branches WHERE id=?)
            """, (branch, branch)).fetchone()[0]
            self.assertEqual(valid, 0)
        self.assertEqual(self.connection.execute("SELECT sql FROM sqlite_master WHERE name='messages_session'").fetchone()[0], 'CREATE INDEX messages_session ON messages(session_id)')

    def assert_guards(self):
        for sql in ("UPDATE messages SET created_at='changed'", "UPDATE message_parts SET payload='{}'", "INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES('bad','m',99,'text','{}')"):
            with self.assertRaises(sqlite3.IntegrityError):
                self.connection.execute(sql)
            self.connection.rollback()

    def test_preview_does_not_change_facts_schema_or_create_backup(self):
        before, schema = self.facts(), self.schema()
        self.assertIsNone(self.migrate(False))
        self.assertEqual((self.facts(), self.schema()), (before, schema))
        self.assertEqual(list(self.path.glob('*.before-schema16-*.bak')), [])

    def test_failure_rolls_back_payload_positions_budget_provider_floor_index_and_guards(self):
        before, schema = self.facts(), self.schema()
        apply = migration.apply
        def fail(connection):
            apply(connection)
            raise ValueError('injected failure')
        with patch.object(migration, 'apply', fail), self.assertRaisesRegex(ValueError, 'injected failure'):
            self.migrate()
        self.assertEqual((self.facts(), self.schema()), (before, schema))
        self.assertEqual(self.connection.execute("PRAGMA user_version").fetchone()[0], 15)
        self.assert_guards()

    def test_running_ash_blocks_apply_before_backup(self):
        import fcntl
        with (self.path / 'ash.lock').open('a') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with self.assertRaisesRegex(ValueError, 'Ash is running'):
                self.migrate()
        self.assertEqual(list(self.path.glob('*.before-schema16-*.bak')), [])


class UpgradeChainTests(MigrationFixture, unittest.TestCase):
    def test_old_targets_are_frozen_and_upgrade_chain_reaches_current_schema(self):
        with contextlib.redirect_stdout(io.StringIO()):
            for version in (11, 12, 13, 14, 15):
                load_migration(version).migrate(self.path, True)
        with contextlib.closing(sqlite3.connect(':memory:')) as frozen:
            frozen.executescript('CREATE TABLE sessions(id TEXT PRIMARY KEY);' + SCHEMA15)
            def definitions(c):
                return [(kind, name, ' '.join(sql.split())) for kind, name, sql in c.execute(
                    "SELECT type,name,sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY type,name")]
            self.assertEqual(definitions(self.connection), definitions(frozen))
            with contextlib.redirect_stdout(io.StringIO()):
                migration.migrate(self.path, True)
            frozen.executescript('CREATE INDEX messages_session ON messages(session_id);')
            self.assertEqual(definitions(self.connection), definitions(frozen))
        frozen16 = Path(__file__).parent / 'fixtures/messages-schema16.sql'
        with contextlib.closing(sqlite3.connect(':memory:')) as current:
            current.executescript('CREATE TABLE sessions(id TEXT PRIMARY KEY);' + frozen16.read_text())
            self.assertEqual(definitions(self.connection), definitions(current))


if __name__ == '__main__':
    unittest.main()
