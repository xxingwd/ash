"""Safety boundaries of explicit, empty-only retired Bot workspace cleanup."""
import ast
import contextlib
import importlib.util
import io
import re
import sqlite3
import subprocess
import tempfile
import unittest
import uuid
from pathlib import Path
from unittest.mock import patch

import test_migrate_schema25 as source_fixture

spec = importlib.util.spec_from_file_location(
    'cleanup_bot_workspace', Path(__file__).with_name('cleanup-bot-workspace.py'))
cleanup = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cleanup)


class BotWorkspaceCleanupTests(unittest.TestCase):
    version = 25

    def setUp(self):
        source_fixture.GenericBotMigrationTests.setUp(self)
        source_fixture.migration.apply(self.c, accept_bot_policy_change=True)
        self.c.execute('PRAGMA user_version=25')
        self.project = str(uuid.uuid4())
        self.workspace = self.path / 'bots' / self.project / 'workspace'
        self.workspace.mkdir(parents=True)
        self.c.execute('INSERT INTO projects(id,directory,name) VALUES(?,?,?)',
                       (self.project, str(self.workspace), 'Retired Bot workspace'))
        self.c.execute('INSERT INTO bot_workspaces(project_id,bot_id) VALUES(?,NULL)',
                       (self.project,))
        self.c.commit()
        # Most cases isolate the filesystem/SQL contract from tmux availability.
        # ensure_no_terminals itself is exercised separately without launching a server.
        guard = patch.object(cleanup, 'ensure_no_terminals')
        self.no_terminals = guard.start()
        self.addCleanup(guard.stop)

    facts = source_fixture.GenericBotMigrationTests.facts

    def reclaim(self, write=True, project=None):
        with contextlib.redirect_stdout(io.StringIO()):
            return cleanup.cleanup(self.path, project or self.project, write)

    def backups(self):
        return list(self.path.glob('*.bak'))

    def assert_rejected(self, message):
        before, backups = self.facts(), self.backups()
        for write in [False, True]:
            with self.assertRaisesRegex(ValueError, message):
                self.reclaim(write)
            self.assertEqual(self.facts(), before)
            self.assertEqual(self.backups(), backups)
        self.assertTrue(self.workspace.is_dir())

    def test_preview_is_read_only_and_apply_backs_up_only_before_empty_reclamation(self):
        before = self.facts()
        self.assertFalse(self.reclaim(False))
        self.assertEqual(self.facts(), before)
        self.assertEqual(self.backups(), [])
        self.assertTrue(self.workspace.is_dir())
        self.assertTrue(self.reclaim())
        self.assertFalse(self.workspace.exists())
        self.assertTrue(self.workspace.parent.is_dir())
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], self.version)
        after = self.facts()
        for table, rows in before.items():
            expected = [row for row in rows if row[1] != self.project] if table in {'projects', 'bot_workspaces'} else rows
            self.assertEqual(after[table], expected, table)
        backup, = self.backups()
        self.assertEqual(backup.stat().st_mode & 0o777, 0o600)
        with contextlib.closing(sqlite3.connect(backup)) as saved:
            self.assertEqual(self.facts(saved), before)
        self.assertFalse(self.reclaim())
        self.assertEqual(self.facts(), after)
        self.assertEqual(self.backups(), [backup])
        self.assertEqual((self.path / 'workspace/keep.txt').read_text(), 'user-owned project files')

    def test_live_owner_and_each_reference_class_are_rejected_without_backup(self):
        mutations = [
            ('UPDATE bot_workspaces SET bot_id=\'one\' WHERE project_id=?', 'live Bot'),
            ('UPDATE sessions SET project_id=? WHERE id=\'other\'', 'referenced'),
            ('UPDATE session_workspaces SET project_id=? WHERE session_id=\'other\'', 'referenced'),
            ('INSERT INTO bot_allowed_projects(bot_id,project_id) VALUES(\'one\',?)', 'referenced'),
        ]
        for sql, message in mutations:
            with self.subTest(sql=sql):
                self.c.execute('SAVEPOINT reference_case')
                self.c.execute(sql, (self.project,))
                self.c.execute('RELEASE reference_case')
                self.c.commit()
                self.assert_rejected(message)
                if 'SET bot_id' in sql:
                    self.c.execute('UPDATE bot_workspaces SET bot_id=NULL WHERE project_id=?', (self.project,))
                elif sql.startswith('UPDATE sessions'):
                    self.c.execute("UPDATE sessions SET project_id='q' WHERE id='other'")
                elif sql.startswith('UPDATE session_workspaces'):
                    self.c.execute("UPDATE session_workspaces SET project_id='q' WHERE session_id='other'")
                else:
                    self.c.execute('DELETE FROM bot_allowed_projects WHERE project_id=?', (self.project,))
                self.c.commit()

    def test_unmarked_business_projects_and_noncanonical_identities_are_never_adopted(self):
        self.c.execute('DELETE FROM bot_workspaces WHERE project_id=?', (self.project,))
        self.c.commit()
        self.assert_rejected('not a Bot-owned workspace')
        before = self.facts()
        for identity in ['p', 'AAAAAAAA-AAAA-4AAA-8AAA-AAAAAAAAAAAA', '../../workspace']:
            with self.subTest(identity=identity), self.assertRaises(ValueError):
                self.reclaim(project=identity)
        self.assertEqual(self.facts(), before)
        self.assertEqual(self.backups(), [])

    def test_nonempty_workspaces_and_external_directory_paths_keep_every_file(self):
        (self.workspace / 'keep.txt').write_text('owned user output')
        self.assert_rejected('not empty')
        self.assertEqual((self.workspace / 'keep.txt').read_text(), 'owned user output')
        external = self.path / 'external-user-directory'
        external.mkdir()
        (external / 'keep.txt').write_text('user-owned project files')
        self.c.execute('UPDATE projects SET directory=? WHERE id=?', (str(external), self.project))
        self.c.commit()
        self.assert_rejected('path does not match')
        self.assertEqual((external / 'keep.txt').read_text(), 'user-owned project files')

    def test_workspace_symlink_is_not_followed_even_when_the_target_is_empty(self):
        self.workspace.rmdir()
        external = self.path / 'external-empty'
        external.mkdir()
        self.workspace.symlink_to(external, target_is_directory=True)
        self.assert_rejected('symlink or non-directory')
        self.assertTrue(self.workspace.is_symlink())
        self.assertTrue(external.is_dir())

    def test_ancestor_symlinks_and_nondirectory_components_are_not_followed(self):
        self.workspace.rmdir()
        self.workspace.parent.rmdir()
        external = self.path / 'external'
        external.mkdir()
        (external / 'workspace').mkdir()
        (external / 'workspace/keep.txt').write_text('external evidence')
        self.workspace.parent.symlink_to(external, target_is_directory=True)
        before = self.facts()
        with self.assertRaisesRegex(ValueError, 'symlink or non-directory'):
            self.reclaim()
        self.assertEqual(self.facts(), before)
        self.assertEqual(self.backups(), [])
        self.assertEqual((external / 'workspace/keep.txt').read_text(), 'external evidence')
        self.workspace.parent.unlink()
        self.workspace.parent.write_text('not a directory')
        with self.assertRaisesRegex(ValueError, 'symlink or non-directory'):
            self.reclaim()
        self.assertEqual(self.workspace.parent.read_text(), 'not a directory')
        self.assertEqual(self.facts(), before)
        self.assertEqual(self.backups(), [])

    def test_a_missing_workspace_finishes_metadata_reclamation_without_recreating_anything(self):
        self.workspace.rmdir()
        before = self.facts()
        self.assertFalse(self.reclaim(False))
        self.assertEqual(self.facts(), before)
        self.assertEqual(self.backups(), [])
        self.assertTrue(self.reclaim())
        self.assertIsNone(self.c.execute('SELECT id FROM projects WHERE id=?', (self.project,)).fetchone())
        self.assertFalse(self.workspace.exists())
        self.assertTrue(self.workspace.parent.is_dir())
        self.assertFalse(self.reclaim())

    def test_database_failure_after_rmdir_retains_metadata_and_retry_finishes(self):
        self.c.execute("CREATE TRIGGER reject_cleanup BEFORE DELETE ON bot_workspaces BEGIN SELECT RAISE(ABORT,'injected cleanup failure'); END")
        self.c.commit()
        before = self.facts()
        with self.assertRaisesRegex(sqlite3.IntegrityError, 'injected cleanup failure'):
            self.reclaim()
        self.assertFalse(self.workspace.exists())
        self.assertEqual(self.facts(), before)
        backup, = self.backups()
        self.assertEqual(backup.stat().st_mode & 0o777, 0o600)
        with contextlib.closing(sqlite3.connect(backup)) as saved:
            self.assertEqual(self.facts(saved), before)
        self.c.execute('DROP TRIGGER reject_cleanup')
        self.c.commit()
        self.assertTrue(self.reclaim())
        self.assertFalse(self.workspace.exists())
        self.assertEqual(self.c.execute('SELECT * FROM bot_workspaces WHERE project_id=?', (self.project,)).fetchall(), [])
        self.assertEqual(self.c.execute('PRAGMA foreign_key_check').fetchall(), [])

    def test_backup_time_path_replacement_or_new_files_preserve_metadata_and_both_paths(self):
        backup_database = cleanup.backup_database
        for change in ['replace-empty', 'replace-nonempty', 'new-file', 'missing-parent-recreated']:
            with self.subTest(change=change):
                project = str(uuid.uuid4())
                workspace = self.path / 'bots' / project / 'workspace'
                workspace.mkdir(parents=True)
                self.c.execute('INSERT INTO projects(id,directory) VALUES(?,?)', (project, str(workspace)))
                self.c.execute('INSERT INTO bot_workspaces(project_id,bot_id) VALUES(?,NULL)', (project,))
                self.c.commit()
                if change == 'missing-parent-recreated':
                    workspace.rmdir()
                    workspace.parent.rmdir()
                before = self.facts()
                backups = self.backups()
                retained = workspace.parent.with_name(project + '-retained')

                def replace_after_backup(*args, **kwargs):
                    result = backup_database(*args, **kwargs)
                    if change.startswith('replace-'):
                        workspace.parent.rename(retained)
                    if change != 'new-file':
                        workspace.mkdir(parents=True)
                    if change in ['replace-nonempty', 'new-file', 'missing-parent-recreated']:
                        (workspace / 'keep.txt').write_text('file created during backup')
                    return result

                with patch.object(cleanup, 'backup_database', replace_after_backup):
                    with self.assertRaisesRegex(ValueError, 'identity changed|not empty'):
                        self.reclaim(project=project)
                self.assertEqual(self.facts(), before)
                self.assertEqual(len(self.backups()), len(backups) + 1)
                self.assertTrue(workspace.is_dir())
                if change.startswith('replace-'):
                    self.assertTrue((retained / 'workspace').is_dir())
                if change != 'replace-empty':
                    self.assertEqual((workspace / 'keep.txt').read_text(), 'file created during backup')

    def test_reference_added_during_backup_is_rechecked_before_removing_the_empty_directory(self):
        backup_database = cleanup.backup_database
        protected = None

        def reference_after_backup(*args, **kwargs):
            nonlocal protected
            result = backup_database(*args, **kwargs)
            self.c.execute("UPDATE session_workspaces SET project_id=? WHERE session_id='other'", (self.project,))
            self.c.commit()
            protected = self.facts()
            return result

        with patch.object(cleanup, 'backup_database', reference_after_backup):
            with self.assertRaisesRegex(ValueError, 'referenced'):
                self.reclaim()
        self.assertIsNotNone(protected)
        self.assertEqual(self.facts(), protected)
        self.assertTrue(self.workspace.is_dir())
        self.assertEqual(len(self.backups()), 1)

    def test_lock_version_and_terminal_checks_fail_closed_before_backup(self):
        import fcntl
        before = self.facts()
        with (self.path / 'ash.lock').open('a') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            self.assertFalse(self.reclaim(False))
            with self.assertRaisesRegex(ValueError, 'Ash is running'):
                self.reclaim()
        for version in [24, 29, 36, 39, 999]:
            self.c.execute(f'PRAGMA user_version={version}')
            self.c.commit()
            with self.assertRaisesRegex(ValueError, f'; found {version}$'):
                self.reclaim()
        self.c.execute(f'PRAGMA user_version={self.version}')
        self.c.commit()
        self.no_terminals.side_effect = ValueError('workspace still has live terminals')
        self.assert_rejected('live terminals')
        self.assertEqual(self.facts(), before)
        self.assertEqual(self.backups(), [])


class Schema28BotWorkspaceCleanupTests(BotWorkspaceCleanupTests):
    version = 28
    schema_dir = Path(__file__).resolve().parents[1] / 'crates/ash-migrate/src/v27'
    schema_prefix = ""
    schema_suffix = ""

    def schema_sql(self, name):
        return (self.schema_dir / name).read_text()

    def schema(self):
        return self.schema_prefix + ''.join(self.schema_sql(name) for name in [
            'storage/base.sql', 'turn_storage.sql', 'turn_branch_storage.sql',
            'storage/workspaces.sql', 'creation_storage.sql', 'bot_turn_storage.sql',
            'bot_thread_storage.sql',
        ]) + self.schema_suffix + 'COMMIT;'

    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.path = Path(self.directory.name)
        self.c = sqlite3.connect(self.path / 'ash.sqlite3')
        self.addCleanup(self.c.close)
        self.c.executescript(self.schema())
        self.c.execute('PRAGMA foreign_keys=ON')
        self.c.execute(f'PRAGMA user_version={self.version}')
        self.c.execute('BEGIN')
        for project in ['p', 'q']:
            self.c.execute('INSERT INTO projects(id,directory) VALUES(?,?)',
                           (project, str(self.path / ('workspace' if project == 'p' else 'other-workspace'))))
        for session, project in [('one', 'p'), ('other', 'q')]:
            self.c.execute(
                'INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at) '
                'VALUES(?,?,?,?,?,\'{}\',\'t\',\'t\')',
                (session, project, session, session + '-b', session))
            self.c.execute('INSERT INTO branches(id,session_id,request,next_queue) VALUES(?,?,\'{}\',1)',
                           (session + '-b', session))
            self.c.execute('INSERT INTO session_workspaces VALUES(?,?)', (session, project))
        self.c.execute('INSERT INTO bots(session_id,enabled,creation_spec) VALUES(\'one\',1,\'{}\')')
        self.c.execute('INSERT INTO host_operations VALUES(\'one\',\'op\',\'{}\',\'{}\')')
        self.project = str(uuid.uuid4())
        self.workspace = self.path / 'bots' / self.project / 'workspace'
        self.workspace.mkdir(parents=True)
        self.c.execute('INSERT INTO projects(id,directory,name) VALUES(?,?,?)',
                       (self.project, str(self.workspace), 'Retired Bot workspace'))
        self.c.execute('INSERT INTO bot_workspaces(project_id,bot_id) VALUES(?,NULL)', (self.project,))
        self.c.commit()
        workspace = self.path / 'workspace'
        workspace.mkdir()
        (workspace / 'keep.txt').write_text('user-owned project files')
        guard = patch.object(cleanup, 'ensure_no_terminals')
        self.no_terminals = guard.start()
        self.addCleanup(guard.stop)


class Schema35BotWorkspaceCleanupTests(Schema28BotWorkspaceCleanupTests):
    version = 35
    schema_dir = Path(__file__).resolve().parents[1] / 'crates/ash-migrate/src/v35'
    schema_prefix = "BEGIN IMMEDIATE;\n"

    def schema_sql(self, name):
        return (self.schema_dir / Path(name).name).read_text()


class Schema40BotWorkspaceCleanupTests(Schema35BotWorkspaceCleanupTests):
    version = 40


def migration_schema(version):
    # Read the same frozen SQL literals used by the Rust migration, not a copy.
    source = (Path(__file__).resolve().parents[1] / f'crates/ash-migrate/src/to_v{version}.rs').read_text()
    match = re.search(r'pub\(super\) const SCHEMA: &str = ("(?:[^"\\]|\\.)*");', source)
    if match is None:
        raise ValueError(f'cannot find schema {version} SQL')
    return ast.literal_eval(match.group(1).replace("\n", "\\n"))


class Schema41BotWorkspaceCleanupTests(Schema35BotWorkspaceCleanupTests):
    version = 41
    schema_suffix = migration_schema(41)

    def test_start_receipts_are_preserved_in_database_and_backup(self):
        self.c.execute("INSERT INTO session_starts VALUES('one','p','m','one-b','input','hash')")
        self.c.commit()
        self.assertTrue(self.reclaim())
        for connection in [self.c, sqlite3.connect(self.backups()[0])]:
            try:
                self.assertEqual(connection.execute('SELECT session_id FROM session_starts').fetchall(), [('one',)])
                self.assertEqual(connection.execute('SELECT * FROM session_start_tombstones').fetchall(), [])
            finally:
                if connection is not self.c:
                    connection.close()


class Schema42BotWorkspaceCleanupTests(Schema41BotWorkspaceCleanupTests):
    version = 42
    schema_suffix = migration_schema(41) + migration_schema(42)


class Schema43BotWorkspaceCleanupTests(Schema42BotWorkspaceCleanupTests):
    version = 43
    schema_suffix = migration_schema(41) + migration_schema(42) + migration_schema(43)

    def test_existing_bot_schedules_survive_reclamation_and_backup(self):
        self.c.execute(
            "INSERT INTO bot_schedules(id,bot_id,config,next_at,revision,last_run,running_at) "
            "VALUES('schedule','one','{}',123,7,'last',456)"
        )
        self.c.commit()
        expected = self.c.execute('SELECT * FROM bot_schedules').fetchall()
        self.assertTrue(self.reclaim())
        with contextlib.closing(sqlite3.connect(self.backups()[0])) as saved:
            for connection in [self.c, saved]:
                self.assertEqual(connection.execute('SELECT * FROM bot_schedules').fetchall(), expected)
                self.assertEqual(connection.execute('PRAGMA foreign_key_check').fetchall(), [])


class Schema45BotWorkspaceCleanupTests(Schema35BotWorkspaceCleanupTests):
    version = 45

    def schema(self):
        return (self.schema_dir.parent / 'schema_45.sql').read_text()


class TerminalInspectionTests(unittest.TestCase):
    def test_private_socket_query_never_starts_or_stops_a_server_and_rejects_matching_sessions(self):
        directory = Path('/fixture/data')
        project = str(uuid.uuid4())
        response = subprocess.CompletedProcess([], 0, stdout=f'other_0\n{project}_3\n', stderr='')
        with patch.object(cleanup.subprocess, 'run', return_value=response) as run:
            with self.assertRaisesRegex(ValueError, 'live terminals'):
                cleanup.ensure_no_terminals(directory, project)
        command = run.call_args.args[0]
        self.assertEqual(command[0], 'tmux')
        self.assertEqual(command[command.index('-L') + 1], f'ash-{uuid.uuid5(uuid.NAMESPACE_URL, str(directory))}')
        self.assertIn('list-sessions', command)
        self.assertFalse(any(token in command for token in ['new-session', 'kill-session', 'kill-server']))
        self.assertNotIn('TMUX', run.call_args.kwargs['env'])
        self.assertNotIn('TMUX_TMPDIR', run.call_args.kwargs['env'])
        self.assertEqual(run.call_args.kwargs['timeout'], 5)

    def test_no_server_is_safe_but_missing_binary_timeout_and_unknown_errors_fail_closed(self):
        for error in ['no server running on /fixture/socket\n', 'error connecting to /fixture/socket (No such file or directory)\n']:
            with patch.object(cleanup.subprocess, 'run', return_value=subprocess.CompletedProcess([], 1, '', error)):
                cleanup.ensure_no_terminals(Path('/fixture/data'), str(uuid.uuid4()))
        for result in [FileNotFoundError('tmux missing'), subprocess.TimeoutExpired('tmux', 5), subprocess.CompletedProcess([], 1, '', 'permission denied')]:
            with self.subTest(result=result):
                kwargs = {'side_effect': result} if isinstance(result, Exception) else {'return_value': result}
                with patch.object(cleanup.subprocess, 'run', **kwargs), self.assertRaisesRegex(ValueError, 'cannot .*tmux'):
                    cleanup.ensure_no_terminals(Path('/fixture/data'), str(uuid.uuid4()))


if __name__ == '__main__':
    unittest.main()
