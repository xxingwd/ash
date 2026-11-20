#!/usr/bin/env python3
"""Offline schema 23 → 24: persist each Session's existing project workspace.

Backfill every root and child Session from its owning project_id. Session product
ownership and collaboration topology remain unchanged. Preserve all definitions,
messages, Parts, queue states, Bot enablement, preferences and operation receipts;
this migration neither recovers execution permission nor touches project files.
Stop Ash before --apply; preview first. Only the main schema 23 is accepted.
"""
import contextlib
import re
import sqlite3
from pathlib import Path

from migration import migrate as migrate_database, open_database, run_cli

ROOT = Path(__file__).resolve().parent.parent
SOURCE_SCHEMA23 = (ROOT / 'scripts/fixtures/workspaces-source-schema23.sql').read_text()
# Versioned output: later runtime schemas must not change this migration.
WORKSPACES_SCHEMA24 = """CREATE TABLE session_workspaces(
    session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    project_id TEXT NOT NULL REFERENCES projects(id)
);"""


def normalized_sql(sql):
    # SQLite quotes a table name after ALTER TABLE RENAME, and ADD COLUMN changes
    # whitespace. These fixed source definitions contain no quoted string bodies.
    return re.sub(r'\s+|"', '', sql).casefold()


def validate_schema23(c):
    if c.execute("SELECT 1 FROM sqlite_master WHERE name='session_workspaces'").fetchone():
        raise ValueError('requires schema 23: session_workspaces already exists')
    with contextlib.closing(sqlite3.connect(':memory:')) as expected:
        expected.executescript(SOURCE_SCHEMA23)
        for table in ['projects', 'sessions', 'agent_creations', 'host_operations']:
            for pragma in ['table_info', 'foreign_key_list', 'index_list']:
                if c.execute(f'PRAGMA {pragma}({table})').fetchall() != expected.execute(f'PRAGMA {pragma}({table})').fetchall():
                    raise ValueError(f'requires schema 23: unexpected {table} shape')
            actual = c.execute("SELECT sql FROM sqlite_master WHERE type='table' AND name=?", (table,)).fetchone()
            sql = expected.execute("SELECT sql FROM sqlite_master WHERE name=?", (table,)).fetchone()[0]
            if actual is None or normalized_sql(actual[0]) != normalized_sql(sql):
                raise ValueError(f'requires schema 23: unexpected {table} constraints')
            if c.execute("SELECT 1 FROM sqlite_master WHERE type='trigger' AND tbl_name=?", (table,)).fetchone():
                raise ValueError(f'requires schema 23: unexpected {table} trigger')


def apply(c):
    validate_schema23(c)
    c.execute(WORKSPACES_SCHEMA24)
    c.execute('INSERT INTO session_workspaces SELECT id,project_id FROM sessions')


def migrate(directory, write=False):
    # Validate previews too, before the common framework can create a backup.
    with open_database(directory, False) as (_, c):
        if c.execute('PRAGMA user_version').fetchone()[0] == 23:
            validate_schema23(c)
    return migrate_database(directory, write, source_version=23, target_version=24,
                            apply_migration=apply)


if __name__ == '__main__':
    run_cli(migrate, __doc__)
