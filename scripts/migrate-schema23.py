#!/usr/bin/env python3
"""Offline schema 22 → 23: trusted host collaboration operation identities.

Preserve tool creation identities and all existing messages, sources, Bot models,
channels and history. Make agent_creations.source_part nullable and add a distinct
source_operation key; no fake tool Part is created. Add an acceptance ledger whose
receipts survive target deletion until their owner Session is deleted. This is not
an execution log and does not restore scheduling permission. Stop Ash before apply.
"""
import contextlib
import sqlite3
from pathlib import Path

from migration import migrate as migrate_database, open_database, run_cli

ROOT = Path(__file__).resolve().parent.parent
OLD_MESSAGES = (ROOT / 'scripts/fixtures/messages-schema22.sql').read_text()
# Versioned output: later runtime schemas must not change this offline migration.
CREATIONS_SCHEMA23 = """CREATE TABLE agent_creations (
    session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    source_session TEXT NOT NULL,
    source_part TEXT,
    input_id TEXT,
    request TEXT NOT NULL,
    source_operation TEXT,
    CHECK((source_part IS NOT NULL AND source_operation IS NULL)
        OR (source_part IS NULL AND source_operation IS NOT NULL)),
    UNIQUE(source_session,source_part),
    UNIQUE(source_session,source_operation)
);"""
OPERATIONS_SCHEMA23 = """CREATE TABLE host_operations(
    owner_session TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    operation_id TEXT NOT NULL,
    request TEXT NOT NULL CHECK(json_valid(request)),
    receipt TEXT NOT NULL CHECK(json_valid(receipt)),
    PRIMARY KEY(owner_session,operation_id)
);"""


def creation_schema(script):
    return script[script.index('CREATE TABLE agent_creations ('):].strip()


def validate_schema22(c):
    if c.execute("SELECT 1 FROM sqlite_master WHERE name='host_operations'").fetchone():
        raise ValueError('requires schema 22: host_operations already exists')
    if c.execute("SELECT 1 FROM sqlite_master WHERE type='trigger' AND tbl_name='agent_creations'").fetchone():
        raise ValueError('requires schema 22: unexpected agent_creations trigger')
    with contextlib.closing(sqlite3.connect(':memory:')) as expected:
        expected.execute(creation_schema(OLD_MESSAGES))
        for pragma in ['table_info', 'foreign_key_list', 'index_list']:
            if c.execute(f'PRAGMA {pragma}(agent_creations)').fetchall() != expected.execute(f'PRAGMA {pragma}(agent_creations)').fetchall():
                raise ValueError('requires schema 22: unexpected agent_creations shape')
        old_sql = expected.execute("SELECT sql FROM sqlite_master WHERE name='agent_creations'").fetchone()[0]
        actual = c.execute("SELECT sql FROM sqlite_master WHERE name='agent_creations'").fetchone()
        if actual is None or ' '.join(actual[0].split()) != ' '.join(old_sql.split()):
            raise ValueError('requires schema 22: unexpected agent_creations constraints')
    for table, required in {
        'sessions': {'id', 'parent_id', 'root_id', 'config', 'selected_branch_id', 'revision'},
        'projects': {'sort_order'},
        'bots': {'session_id', 'enabled', 'creation_spec', 'model_override'},
        'branches': {'id', 'provider_floor'},
    }.items():
        if not required <= {row[1] for row in c.execute(f'PRAGMA table_info({table})')}:
            raise ValueError(f'requires schema 22: unexpected {table} shape')
    row = c.execute("SELECT sql FROM sqlite_master WHERE name='message_parts'").fetchone()
    if row is None or "'response_end'" not in row[0] or "'continuation_reset'" not in row[0]:
        raise ValueError('requires schema 22: missing unified context boundaries')


def apply(c):
    validate_schema22(c)
    c.execute(CREATIONS_SCHEMA23.replace('agent_creations', 'agent_creations_schema23', 1))
    c.execute('''INSERT INTO agent_creations_schema23(rowid,session_id,source_session,source_part,input_id,request)
                 SELECT rowid,session_id,source_session,source_part,input_id,request FROM agent_creations''')
    c.execute('DROP TABLE agent_creations')
    c.execute('ALTER TABLE agent_creations_schema23 RENAME TO agent_creations')
    c.execute(OPERATIONS_SCHEMA23)


def migrate(directory, write=False):
    with open_database(directory, False) as (_, c):
        if c.execute('PRAGMA user_version').fetchone()[0] == 22:
            validate_schema22(c)
    return migrate_database(directory, write, source_version=22, target_version=23,
                            apply_migration=apply)


if __name__ == '__main__':
    run_cli(migrate, __doc__)
