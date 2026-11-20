import contextlib
import copy
import io
import json
import sqlite3
import unittest
from unittest.mock import patch

from migration_fixture import load_migration
import test_migrate_schema24 as source_fixture

migration = load_migration(25)
previous = load_migration(24)


class GenericBotMigrationTests(unittest.TestCase):
    def setUp(self):
        source_fixture.SessionWorkspaceMigrationTests.setUp(self)
        previous.apply(self.c)
        self.c.execute('PRAGMA user_version=24')
        for bot in ['one', 'two']:
            profile = copy.deepcopy(migration.PROFILES['legacy'])
            profile['skills'] = None if bot == 'one' else ['review']
            profile['mcp_servers'] = ['fixture'] if bot == 'one' else []
            config = {'model': f'p/current-{bot}', 'profile': profile,
                      'system_prompt': migration.PROFILES['base_system_prompt'] if bot == 'one' else None}
            initial = {'id': bot, 'project_id': 'p', 'config': {
                'name': f'Original {bot}', 'profile': copy.deepcopy(migration.PROFILES['legacy']),
                'model': None if bot == 'one' else 'p/original', 'enabled': bot == 'one',
            }}
            self.c.execute('UPDATE sessions SET config=? WHERE id=?', (json.dumps(config), bot))
            self.c.execute('UPDATE bots SET creation_spec=?,model_override=? WHERE session_id=?',
                           (json.dumps(initial), None if bot == 'one' else 'p/current-two', bot))
        self.c.commit()

    facts = source_fixture.SessionWorkspaceMigrationTests.facts
    objects = source_fixture.SessionWorkspaceMigrationTests.objects

    def migrate(self, write=True, accept=True):
        with contextlib.redirect_stdout(io.StringIO()):
            return migration.migrate(self.path, write, accept_bot_policy_change=accept)

    def test_preserves_workspace_routes_history_and_model_intent_with_explicit_policy_acceptance(self):
        before = self.facts()
        backup = self.migrate()
        after = self.facts()
        self.assertEqual(set(after) - set(before), {'bot_workspaces', 'bot_allowed_projects'})
        self.assertEqual(after['bot_workspaces'], [])
        self.assertEqual(after['bot_allowed_projects'], [])
        for table in before.keys() - {'bots', 'sessions'}:
            self.assertEqual(after[table], before[table], table)
        session_columns = ['rowid'] + [row[1] for row in self.c.execute('PRAGMA table_info(sessions)')]
        config_column = session_columns.index('config')
        for old, new in zip(before['sessions'], after['sessions']):
            old_config, new_config = json.loads(old[config_column]), json.loads(new[config_column])
            if old[session_columns.index('id')] in ['one', 'two']:
                old_profile = old_config.pop('profile')
                new_profile = new_config.pop('profile')
                expected = copy.deepcopy(migration.PROFILES['generic'])
                expected['skills'] = old_profile['skills']
                expected['mcp_servers'] = old_profile['mcp_servers']
                self.assertEqual(new_profile, expected)
                self.assertEqual(new_config, old_config)
                self.assertEqual(new[:config_column] + new[config_column + 1:], old[:config_column] + old[config_column + 1:])
            else:
                self.assertEqual(new, old)
        columns = ['rowid'] + [row[1] for row in self.c.execute('PRAGMA table_info(bots)')]
        spec_column = columns.index('creation_spec')
        for old, new in zip(before['bots'], after['bots']):
            original, converted = json.loads(old[spec_column]), json.loads(new[spec_column])
            self.assertEqual(converted['id'], original['id'])
            self.assertEqual(converted['config']['name'], original['config']['name'])
            self.assertEqual(converted['config']['model'], original['config']['model'])
            self.assertEqual(converted['config']['enabled'], original['config']['enabled'])
            self.assertEqual(converted['config']['allowed_projects'], [])
            self.assertNotIn('project_id', converted)
            self.assertNotIn('profile', converted['config'])
            self.assertEqual(new[:spec_column] + new[spec_column + 1:], old[:spec_column] + old[spec_column + 1:])
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 25)
        self.assertEqual(self.c.execute('PRAGMA foreign_key_check').fetchall(), [])
        self.assertEqual(backup.stat().st_mode & 0o777, 0o600)
        with contextlib.closing(sqlite3.connect(backup)) as saved:
            self.assertEqual(self.facts(saved), before)
        self.assertEqual((self.path / 'workspace/keep.txt').read_text(), 'user-owned project files')
        self.assertIsNone(self.migrate())
        self.assertIsNone(self.migrate(False, accept=False))
        self.assertEqual(after, self.facts())

    def test_preview_and_unaccepted_policy_change_never_write_or_create_backup(self):
        before, objects = self.facts(), self.objects()
        self.assertIsNone(self.migrate(False, accept=False))
        with self.assertRaisesRegex(ValueError, 'accept-bot-policy-change'):
            self.migrate(accept=False)
        self.assertEqual(self.facts(), before)
        self.assertEqual(self.objects(), objects)
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 24)
        self.assertEqual(list(self.path.glob('*.bak')), [])

    def test_custom_profile_and_fixed_instructions_are_rejected_even_with_acceptance(self):
        original = self.c.execute("SELECT config FROM sessions WHERE id='one'").fetchone()[0]
        for field, value in [('tools', ['read']), ('instructions', 'private constraint'), ('strict_tools', False), ('unexpected', True)]:
            config = json.loads(original)
            config['profile'][field] = value
            self.c.execute("UPDATE sessions SET config=? WHERE id='one'", (json.dumps(config),))
            self.c.commit()
            for write in [False, True]:
                with self.assertRaisesRegex(ValueError, 'Bot one: custom or non-strict Profile'):
                    self.migrate(write)
            self.assertEqual(list(self.path.glob('*.bak')), [])
        config = json.loads(original)
        config['system_prompt'] = 'retained custom constraints'
        self.c.execute("UPDATE sessions SET config=? WHERE id='one'", (json.dumps(config),))
        self.c.commit()
        with self.assertRaisesRegex(ValueError, 'fixed custom system_prompt'):
            self.migrate()
        self.assertEqual(list(self.path.glob('*.bak')), [])

    def test_creation_snapshot_is_validated_separately_from_current_profile(self):
        row = json.loads(self.c.execute("SELECT creation_spec FROM bots WHERE session_id='one'").fetchone()[0])
        row['config']['profile']['tools'] = ['read']
        self.c.execute("UPDATE bots SET creation_spec=? WHERE session_id='one'", (json.dumps(row),))
        self.c.commit()
        before = self.facts()
        with self.assertRaisesRegex(ValueError, 'Bot one: custom or non-strict Profile'):
            self.migrate()
        self.assertEqual(before, self.facts())
        self.assertEqual(list(self.path.glob('*.bak')), [])

    def test_failure_rolls_back_profile_creation_identity_tables_and_version(self):
        before, objects = self.facts(), self.objects()
        original = migration.apply
        def fail(c, accept=False):
            original(c, accept)
            raise ValueError('injected Bot conversion failure')
        with patch.object(migration, 'apply', fail), self.assertRaisesRegex(ValueError, 'injected Bot'):
            self.migrate()
        self.assertEqual(self.facts(), before)
        self.assertEqual(self.objects(), objects)
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 24)
        backups = list(self.path.glob('*.bak'))
        self.assertEqual(len(backups), 1)
        with contextlib.closing(sqlite3.connect(backups[0])) as saved:
            self.assertEqual(self.facts(saved), before)
        self.migrate()
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 25)

    def test_no_bots_requires_no_policy_acceptance_and_does_not_mark_external_projects_owned(self):
        self.c.execute('DELETE FROM bots')
        self.c.commit()
        before = self.facts()
        self.migrate(accept=False)
        for table, rows in before.items():
            self.assertEqual(self.facts()[table], rows, table)
        self.assertEqual(self.c.execute('SELECT * FROM bot_workspaces').fetchall(), [])

    def test_wrong_shapes_versions_and_running_host_are_rejected_before_backup(self):
        import fcntl
        with (self.path / 'ash.lock').open('a') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with self.assertRaisesRegex(ValueError, 'Ash is running'):
                self.migrate()
        self.c.execute('ALTER TABLE bots ADD COLUMN obsolete TEXT')
        self.c.commit()
        with self.assertRaisesRegex(ValueError, 'unexpected bots shape'):
            self.migrate()
        self.c.execute('ALTER TABLE bots DROP COLUMN obsolete')
        self.c.commit()
        for version in [20, 21, 22, 23, 26]:
            self.c.execute(f'PRAGMA user_version={version}')
            self.c.commit()
            with self.assertRaisesRegex(ValueError, f'requires schema 24; found {version}'):
                self.migrate()
        self.assertEqual(list(self.path.glob('*.bak')), [])


if __name__ == '__main__':
    unittest.main()
