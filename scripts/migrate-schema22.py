#!/usr/bin/env python3
"""Offline schema 21 → 22: persist each Bot's current model override.

Existing Bots are pinned to session.config.model, preserving their actual model
rather than reinterpreting the immutable creation_spec. New Bots can explicitly
follow the ordinary default with a NULL model_override. No session, history,
channel, delivery, creation identity or preference is rewritten.

Stop Ash before --apply; preview first. Only the main schema 21 is accepted.
"""

import contextlib
import json
import sqlite3
from pathlib import Path

from migration import migrate as migrate_database, open_database, run_cli

ROOT = Path(__file__).resolve().parent.parent
BOTS_SCHEMA21 = (ROOT / 'scripts/fixtures/bots-schema21.sql').read_text()


def validate_schema21(connection):
    # Check the whole Bot table shape, not just the version or presence of bots.
    with contextlib.closing(sqlite3.connect(':memory:')) as expected:
        expected.executescript(BOTS_SCHEMA21)
        tables = [name for name, in expected.execute(
            "SELECT name FROM sqlite_master WHERE type='table'")]
        for table in tables:
            actual_columns = connection.execute(f'PRAGMA table_info({table})').fetchall()
            expected_columns = expected.execute(f'PRAGMA table_info({table})').fetchall()
            actual_keys = connection.execute(f'PRAGMA foreign_key_list({table})').fetchall()
            expected_keys = expected.execute(f'PRAGMA foreign_key_list({table})').fetchall()
            if actual_columns != expected_columns or actual_keys != expected_keys:
                raise ValueError(f'requires main schema 21: unexpected {table} shape')
        for kind, name, sql in expected.execute(
                "SELECT type,name,sql FROM sqlite_master WHERE sql IS NOT NULL"):
            actual = connection.execute(
                'SELECT sql FROM sqlite_master WHERE type=? AND name=?', (kind, name)).fetchone()
            if actual is None or ' '.join(actual[0].split()) != ' '.join(sql.split()):
                raise ValueError(f'requires main schema 21: unexpected {name} shape')
    for table, required in {
        'projects': {'id', 'directory', 'name', 'archived', 'sort_order'},
        'sessions': {'id', 'config', 'revision', 'selected_branch_id'},
        'branches': {'id', 'session_id', 'provider_floor'},
    }.items():
        columns = {row[1] for row in connection.execute(f'PRAGMA table_info({table})')}
        if not required <= columns:
            raise ValueError(f'requires main schema 21: unexpected {table} shape')
    row = connection.execute(
        "SELECT sql FROM sqlite_master WHERE type='table' AND name='message_parts'").fetchone()
    if row is None or "'response_end'" not in row[0] or "'continuation_reset'" not in row[0]:
        raise ValueError('requires main schema 21: missing unified context boundaries')
    for bot, config in connection.execute(
            'SELECT b.session_id,s.config FROM bots b LEFT JOIN sessions s ON s.id=b.session_id'):
        try:
            model = json.loads(config)['model']
            if not isinstance(model, str) or not model:
                raise ValueError('model must be a nonempty string')
        except (TypeError, KeyError, ValueError) as error:
            raise ValueError(f'Bot {bot} has no valid current session model') from error


def apply(connection):
    validate_schema21(connection)
    connection.execute('ALTER TABLE bots ADD COLUMN model_override TEXT')
    connection.execute('''UPDATE bots SET model_override=(
        SELECT json_extract(config,'$.model') FROM sessions WHERE id=bots.session_id)''')


def migrate(directory, write=False):
    # Preview validates the source too; rejected shapes never create a backup.
    with open_database(directory, False) as (_, connection):
        if connection.execute('PRAGMA user_version').fetchone()[0] == 21:
            validate_schema21(connection)
    return migrate_database(directory, write, source_version=21, target_version=22,
                            apply_migration=apply)


if __name__ == '__main__':
    run_cli(migrate, __doc__)
