#!/usr/bin/env python3
"""Offline schema 20 → 21: add Bot, channel and delivery persistence.

Schema 21 keeps the main web schema 20 message/context layout and adds the Bot
tables (bots, channels, channel_inputs, bot_tasks, channel_deliveries,
channel_cursors). Existing project ordering, identities, messages, parts and
context payloads are not rewritten.

This migration only accepts the main web schema 20. The former Bot worktree also
called its database schema 20, but it already contains Bot tables and lacks the
web context kinds and project sort_order. That heterogeneous database is
rejected rather than imported or treated as web schema 20; keep it in a separate
data directory or reconcile it manually. No automatic Bot-worktree data rescue
is provided.

Stop Ash before --apply.
"""

import sqlite3
from pathlib import Path

from migration import migrate as migrate_database, open_database, run_cli

ROOT = Path(__file__).resolve().parent.parent
BOTS_SCHEMA = (ROOT / 'crates/ash-app/src/storage/bots.sql').read_text()


def statements(script):
    statement = ''
    for line in script.splitlines(keepends=True):
        statement += line
        if sqlite3.complete_statement(statement):
            yield statement
            statement = ''
    if statement.strip():
        raise ValueError('incomplete Bot schema')


def validate_web_schema20(connection):
    tables = {name for name, in connection.execute(
        "SELECT name FROM sqlite_master WHERE type='table'")}
    if {'bots', 'channels'} & tables:
        raise ValueError(
            'refusing Bot-worktree schema 20: Bot tables are already present, so this is '
            'not the main web schema 20. schema 21 does not import or rescue Bot-worktree '
            'data; keep it in a separate data directory or reconcile it manually')
    columns = {row[1] for row in connection.execute('PRAGMA table_info(projects)')}
    if 'sort_order' not in columns:
        raise ValueError(
            'requires the main web schema 20: projects.sort_order is missing; '
            'Bot-worktree schema 20 is not migrated automatically')
    row = connection.execute(
        "SELECT sql FROM sqlite_master WHERE type='table' AND name='message_parts'").fetchone()
    schema = row[0] if row is not None else ''
    if "'response_end'" not in schema or "'continuation_reset'" not in schema:
        raise ValueError(
            'requires the main web schema 20: message_parts lacks the unified context '
            'boundaries; Bot-worktree schema 20 is not migrated automatically')


def apply(connection):
    validate_web_schema20(connection)
    for statement in statements(BOTS_SCHEMA):
        connection.execute(statement)


def validate_source(directory):
    with open_database(directory, False) as (_, connection):
        version = connection.execute('PRAGMA user_version').fetchone()[0]
        if version == 20:
            validate_web_schema20(connection)


def migrate(directory, write=False):
    # Reject a heterogeneous schema 20 before the shared migration creates a backup.
    validate_source(directory)
    return migrate_database(directory, write, source_version=20, target_version=21,
                            apply_migration=apply)


if __name__ == '__main__':
    run_cli(migrate, __doc__)
