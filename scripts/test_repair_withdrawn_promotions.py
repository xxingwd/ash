import contextlib
import fcntl
import importlib.util
import io
import re
import sqlite3
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from migration_fixture import seed_withdrawn_promotions

ROOT = Path(__file__).parent.parent
SPEC = importlib.util.spec_from_file_location(
    'repair_withdrawn_promotions', Path(__file__).with_name('repair-withdrawn-promotions.py'))
repair = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(repair)


class WithdrawnPromotionRepairTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.path = Path(self.directory.name)
        self.c = sqlite3.connect(self.path / 'ash.sqlite3')
        self.addCleanup(self.c.close)
        runtime = (ROOT / 'crates/ash-app/src/storage.rs').read_text()
        schema = re.search(r'const SCHEMA: &str = r#"(.*?)"#;', runtime, re.S).group(1)
        messages = (ROOT / 'crates/ash-app/src/storage/messages.sql').read_text()
        self.c.executescript(schema + messages + 'COMMIT;')
        self.c.execute('PRAGMA user_version=19')
        self.c.execute("INSERT INTO projects(id,directory,sort_order) VALUES('z','/z',7)")
        self.c.commit()
        self.targets = seed_withdrawn_promotions(self.c)

    def run_repair(self, write=True):
        with contextlib.redirect_stdout(io.StringIO()) as output:
            backup = repair.repair(self.path, write)
        return backup, output.getvalue()

    def facts(self, c=None):
        c = c or self.c
        return {table: c.execute(f'SELECT rowid,* FROM "{table}" ORDER BY rowid').fetchall()
                for table, in c.execute("SELECT name FROM sqlite_master WHERE type='table'")}

    def test_repairs_only_target_field_preserves_copy_links_and_private_backup(self):
        before = self.facts()
        expected = {table: list(rows) for table, rows in before.items()}
        index = 1 + [row[1] for row in self.c.execute('PRAGMA table_info(messages)')].index('steer_by')
        for position, row in enumerate(expected['messages']):
            if row[1] in self.targets:
                row = list(row)
                row[index] = None
                expected['messages'][position] = tuple(row)
        schema = self.c.execute('SELECT * FROM sqlite_master').fetchall()
        backup, output = self.run_repair()
        self.assertIn('Found 4 withdrawn followup promotions.', output)
        self.assertEqual(self.facts(), expected)
        self.assertEqual(self.c.execute('SELECT * FROM sqlite_master').fetchall(), schema)
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 19)
        self.assertEqual(self.c.execute('PRAGMA foreign_key_check').fetchall(), [])
        self.assertEqual(self.c.execute('PRAGMA integrity_check').fetchone()[0], 'ok')
        self.assertEqual(backup.stat().st_mode & 0o777, 0o600)
        self.assertTrue(backup.name.startswith('ash.sqlite3.before-withdrawn-promotions-repair-'))
        with contextlib.closing(sqlite3.connect(backup)) as saved:
            self.assertEqual(self.facts(saved), before)
            self.assertEqual(saved.execute('PRAGMA user_version').fetchone()[0], 19)
        self.assertIsNone(self.run_repair()[0])
        self.assertEqual(self.facts(), expected)
        self.assertEqual(len(list(self.path.glob('*.bak'))), 1)

    def test_preview_is_read_only_and_reports_matches_without_backup(self):
        before, data = self.facts(), (self.path / 'ash.sqlite3').read_bytes()
        backup, output = self.run_repair(False)
        self.assertIsNone(backup)
        self.assertIn('Found 4 withdrawn followup promotions.', output)
        self.assertEqual(self.facts(), before)
        self.assertEqual((self.path / 'ash.sqlite3').read_bytes(), data)
        self.assertEqual(list(self.path.glob('*.bak')), [])
        self.assertFalse((self.path / 'ash.lock').exists())

    def test_no_matches_does_not_write_or_create_a_backup(self):
        repair.apply(self.c)
        self.c.commit()
        data = (self.path / 'ash.sqlite3').read_bytes()
        backup, output = self.run_repair()
        self.assertIsNone(backup)
        self.assertIn('Found 0 withdrawn followup promotions.', output)
        self.assertEqual((self.path / 'ash.sqlite3').read_bytes(), data)
        self.assertEqual(list(self.path.glob('*.bak')), [])

    def test_running_host_blocks_apply_before_any_backup_or_change(self):
        before = self.facts()
        with (self.path / 'ash.lock').open('a') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with self.assertRaisesRegex(ValueError, 'Ash is running'):
                self.run_repair()
        self.assertEqual(self.facts(), before)
        self.assertEqual(list(self.path.glob('*.bak')), [])

    def test_failure_after_update_rolls_back_all_data_and_keeps_the_backup(self):
        before, schema = self.facts(), self.c.execute('SELECT * FROM sqlite_master').fetchall()
        apply = repair.apply
        def fail(c):
            apply(c)
            raise ValueError('injected failure')
        with patch.object(repair, 'apply', fail), self.assertRaisesRegex(ValueError, 'injected failure'):
            self.run_repair()
        self.assertEqual(self.facts(), before)
        self.assertEqual(self.c.execute('SELECT * FROM sqlite_master').fetchall(), schema)
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 19)
        backups = list(self.path.glob('*.bak'))
        self.assertEqual(len(backups), 1)
        with contextlib.closing(sqlite3.connect(backups[0])) as saved:
            self.assertEqual(self.facts(saved), before)

    def test_foreign_key_check_failure_rolls_back_updates(self):
        self.c.execute('PRAGMA foreign_keys=OFF')
        self.c.execute("UPDATE branches SET session_id='missing' WHERE id='copy-b'")
        self.c.commit()
        before = self.facts()
        with self.assertRaisesRegex(ValueError, 'foreign key check failed'):
            self.run_repair()
        self.assertEqual(self.facts(), before)
        self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], 19)

    def test_requires_exact_schema19_without_backup_or_changes(self):
        for version in (18, 20):
            with self.subTest(version=version):
                self.c.execute(f'PRAGMA user_version={version}')
                self.c.commit()
                before = self.facts()
                with self.assertRaisesRegex(ValueError, f'requires schema 19; found {version}'):
                    self.run_repair()
                self.assertEqual(self.facts(), before)
                self.assertEqual(self.c.execute('PRAGMA user_version').fetchone()[0], version)
        self.assertEqual(list(self.path.glob('*.bak')), [])


if __name__ == '__main__':
    unittest.main()
