import contextlib
import io
import json
import sqlite3
import unittest
from unittest.mock import patch

from migration_fixture import load_migration
import test_migrate_schema23 as source_fixture

migration = load_migration(24)
previous = load_migration(23)


class SessionWorkspaceMigrationTests(unittest.TestCase):
    def setUp(self):
        source_fixture.HostOperationMigrationTests.setUp(self)
        previous.apply(self.c)
        self.c.execute('PRAGMA user_version=23')
        workspace = self.path / 'workspace'
        workspace.mkdir()
        (workspace / 'keep.txt').write_text('user-owned project files')
        self.c.execute("UPDATE projects SET directory=? WHERE id='p'", (str(workspace),))
        self.c.execute("INSERT INTO projects(id,directory,sort_order) VALUES('q',?,8)",
                       (str(self.path / 'other-workspace'),))
        for name, project, parent, root in [
            ('child', 'p', 'one', 'one'),
            ('other', 'q', None, 'other'),
        ]:
            self.c.execute(
                'INSERT INTO sessions(id,project_id,parent_id,root_id,selected_branch_id,name,config,created_at,updated_at) '
                "VALUES(?,?,?,?,?,?,'{\"model\":\"p/default\"}','t','t')",
                (name, project, parent, root, name + '-b', name))
            self.c.execute("INSERT INTO branches(id,session_id,request) VALUES(?,?,'{}')",
                           (name + '-b', name))
        self.c.execute(
            'INSERT INTO messages(id,session_id,branch_id,role,kind,queue_order,input_origin,input_mode,delivery_kind,created_at) '
            "VALUES('child-u','child','child-b','user','normal',1,'{\"kind\":\"user\"}','followup','queued','t')")
        self.c.execute("INSERT INTO bot_tasks VALUES('child-u','u')")
        self.c.execute(
            'INSERT INTO messages(id,session_id,branch_id,depth,role,kind,execution_kind,started_at,created_at) '
            "VALUES('finished','child','child-b',0,'assistant','normal','running','t','t')")
        baseline = {'kind': 'context_baseline', 'values': [], 'system': 'historical frozen 中🙂'}
        self.c.execute(
            'INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?,?,?,?,?)',
            ('baseline', 'finished', 0, 'context_baseline', json.dumps(baseline)))
        self.c.execute(
            "UPDATE messages SET execution_kind='finished',finished_at='t',result='{}',input_tokens=12 WHERE id='finished'")
        self.c.execute(
            'INSERT INTO host_operations VALUES(?,?,?,?)',
            ('one', 'accepted-operation', '{"workspace":"original"}', '{"target":"child"}'))
        self.c.commit()

    facts = source_fixture.HostOperationMigrationTests.facts
    objects = source_fixture.HostOperationMigrationTests.objects

    def migrate(self, write=True):
        with contextlib.redirect_stdout(io.StringIO()):
            return migration.migrate(self.path, write)

    def test_backfills_roots_and_children_without_rewriting_facts_or_recovering_permission(self):
        before, objects = self.facts(), self.objects()
        backup = self.migrate()
        after = self.facts()
        for table, rows in before.items():
            self.assertEqual(after[table], rows, table)
        self.assertEqual(set(after) - set(before), {'session_workspaces'})
        self.assertEqual(
            self.c.execute('SELECT session_id,project_id FROM session_workspaces ORDER BY session_id').fetchall(),
            [('child', 'p'), ('one', 'p'), ('other', 'q'), ('two', 'p')])
        current_objects = {(kind, name): sql for kind, name, sql in self.objects()}
        self.assertTrue(all(current_objects[kind, name] == sql for kind, name, sql in objects))
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 24)
        self.assertEqual(self.c.execute('PRAGMA foreign_key_check').fetchall(), [])
        self.assertEqual(self.c.execute('PRAGMA integrity_check').fetchone()[0], 'ok')
        self.assertEqual(backup.stat().st_mode & 0o777, 0o600)
        with contextlib.closing(sqlite3.connect(backup)) as saved:
            self.assertEqual(self.facts(saved), before)
            self.assertEqual(saved.execute('PRAGMA user_version').fetchone()[0], 23)
        backups = list(self.path.glob('*.bak'))
        self.assertIsNone(self.migrate())
        self.assertIsNone(self.migrate(False))
        self.assertEqual(self.facts(), after)
        self.assertEqual(list(self.path.glob('*.bak')), backups)

    def test_workspace_foreign_keys_and_session_cascade_never_delete_project_files(self):
        self.migrate()
        external = self.path / 'external-workspace'
        external.mkdir()
        (external / 'keep.txt').write_text('external user files')
        self.c.execute("INSERT INTO projects(id,directory) VALUES('external',?)", (str(external),))
        self.c.execute("UPDATE session_workspaces SET project_id='external' WHERE session_id='child'")
        with self.assertRaises(sqlite3.IntegrityError):
            self.c.execute("UPDATE session_workspaces SET project_id='missing' WHERE session_id='child'")
        with self.assertRaises(sqlite3.IntegrityError):
            self.c.execute("UPDATE session_workspaces SET project_id=NULL WHERE session_id='child'")
        with self.assertRaises(sqlite3.IntegrityError):
            self.c.execute("INSERT INTO session_workspaces VALUES('missing','p')")
        with self.assertRaises(sqlite3.IntegrityError):
            self.c.execute("INSERT INTO session_workspaces VALUES('child','p')")
        with self.assertRaises(sqlite3.IntegrityError):
            self.c.execute("DELETE FROM projects WHERE id='external'")
        self.c.execute("DELETE FROM sessions WHERE id='child'")
        self.c.commit()
        self.assertEqual(self.c.execute("SELECT * FROM session_workspaces WHERE session_id='child'").fetchall(), [])
        self.assertEqual(self.c.execute('SELECT count(*) FROM session_workspaces').fetchone()[0], 3)
        self.assertEqual(self.c.execute("SELECT project_id FROM session_workspaces WHERE session_id='one'").fetchone(), ('p',))
        self.assertEqual(self.c.execute("SELECT count(*) FROM projects WHERE id='external'").fetchone()[0], 1)
        self.assertEqual((external / 'keep.txt').read_text(), 'external user files')
        self.assertEqual((self.path / 'workspace/keep.txt').read_text(), 'user-owned project files')
        self.assertEqual(self.c.execute('PRAGMA foreign_key_check').fetchall(), [])

    def test_preview_validates_without_schema_changes_or_backup(self):
        facts, objects = self.facts(), self.objects()
        self.assertIsNone(self.migrate(False))
        self.assertEqual(self.facts(), facts)
        self.assertEqual(self.objects(), objects)
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 23)
        self.assertEqual(list(self.path.glob('*.bak')), [])

    def test_apply_failure_rolls_back_table_backfill_and_version_with_original_backup(self):
        facts, objects = self.facts(), self.objects()
        original = migration.apply

        def fail(c):
            original(c)
            raise ValueError('injected workspace migration failure')

        with patch.object(migration, 'apply', fail), self.assertRaisesRegex(ValueError, 'injected workspace'):
            self.migrate()
        self.assertEqual(self.facts(), facts)
        self.assertEqual(self.objects(), objects)
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 23)
        backups = list(self.path.glob('*.bak'))
        self.assertEqual(len(backups), 1)
        with contextlib.closing(sqlite3.connect(backups[0])) as saved:
            self.assertEqual(self.facts(saved), facts)
            self.assertEqual(saved.execute('PRAGMA user_version').fetchone()[0], 23)

    def test_rejects_wrong_versions_without_backup(self):
        facts, objects = self.facts(), self.objects()
        for version in [19, 20, 21, 22, 25]:
            with self.subTest(version=version):
                self.c.execute(f'PRAGMA user_version={version}')
                self.c.commit()
                for write in [False, True]:
                    with self.assertRaisesRegex(ValueError, f'requires schema 23; found {version}'):
                        self.migrate(write)
                self.assertEqual(self.facts(), facts)
                self.assertEqual(self.objects(), objects)
        self.assertEqual(list(self.path.glob('*.bak')), [])

    def test_rejects_wrong_source_table_shapes_before_backup_even_in_preview(self):
        for table in ['projects', 'sessions', 'agent_creations', 'host_operations']:
            with self.subTest(table=table):
                self.c.execute(f'ALTER TABLE {table} ADD COLUMN obsolete TEXT')
                self.c.commit()
                facts, objects = self.facts(), self.objects()
                for write in [False, True]:
                    with self.assertRaisesRegex(ValueError, f'unexpected {table} shape'):
                        self.migrate(write)
                self.assertEqual(self.facts(), facts)
                self.assertEqual(self.objects(), objects)
                self.assertEqual(list(self.path.glob('*.bak')), [])
                self.c.execute(f'ALTER TABLE {table} DROP COLUMN obsolete')
                self.c.commit()

    def test_rejects_weakened_schema23_operation_and_creation_constraints(self):
        changes = [
            ('host_operations', ' CHECK(json_valid(request))', ''),
            ('agent_creations', 'source_part IS NOT NULL AND source_operation IS NULL',
             'source_part IS NOT NULL OR source_operation IS NULL'),
        ]
        for table, old, new in changes:
            with self.subTest(table=table):
                sql = self.c.execute('SELECT sql FROM sqlite_master WHERE name=?', (table,)).fetchone()[0]
                rows = self.c.execute(f'SELECT * FROM {table}').fetchall()
                self.assertIn(old, sql)
                self.c.execute(f'DROP TABLE {table}')
                self.c.execute(sql.replace(old, new))
                columns = ','.join('?' for _ in rows[0])
                self.c.executemany(f'INSERT INTO {table} VALUES({columns})', rows)
                self.c.commit()
                for write in [False, True]:
                    with self.assertRaisesRegex(ValueError, f'unexpected {table} constraints'):
                        self.migrate(write)
                self.assertEqual(list(self.path.glob('*.bak')), [])
                self.c.execute(f'DROP TABLE {table}')
                self.c.execute(sql)
                self.c.executemany(f'INSERT INTO {table} VALUES({columns})', rows)
                self.c.commit()

    def test_rejects_preexisting_workspace_table_under_source_version(self):
        self.c.execute('CREATE TABLE session_workspaces(session_id TEXT,project_id TEXT)')
        self.c.commit()
        facts, objects = self.facts(), self.objects()
        for write in [False, True]:
            with self.assertRaisesRegex(ValueError, 'session_workspaces already exists'):
                self.migrate(write)
        self.assertEqual(self.facts(), facts)
        self.assertEqual(self.objects(), objects)
        self.assertEqual(list(self.path.glob('*.bak')), [])

    def test_running_ash_blocks_apply_before_backup_but_read_only_preview_is_allowed(self):
        import fcntl
        facts, objects = self.facts(), self.objects()
        with (self.path / 'ash.lock').open('a') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            self.assertIsNone(self.migrate(False))
            with self.assertRaisesRegex(ValueError, 'Ash is running'):
                self.migrate()
        self.assertEqual(self.facts(), facts)
        self.assertEqual(self.objects(), objects)
        self.assertEqual(list(self.path.glob('*.bak')), [])


if __name__ == '__main__':
    unittest.main()
