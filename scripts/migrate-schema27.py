#!/usr/bin/env python3
"""Offline schema 26 -> 27: compatibility gate for typed Goal continuation inputs.

No tables or historical rows are rewritten. New executions may store an input_origin
with kind=goal; older readers do not understand that payload. The schema version is
therefore advanced even though the relational shape is unchanged. Stop Ash before
--apply. This migration does not arm a Goal, enqueue an input, or grant execution.
"""
import re

from migration import migrate as migrate_database, open_database, run_cli

GOALS_SCHEMA26 = """CREATE TABLE goals(
 session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
 revision INTEGER NOT NULL CHECK(revision>0),
 goal TEXT CHECK(goal IS NULL OR json_valid(goal)),
 updated_by TEXT CHECK(updated_by IS NULL OR json_valid(updated_by))
);"""


def normalized(sql):
    return re.sub(r'\s+|"', '', sql).rstrip(';').casefold()


def validate_schema26(c):
    row = c.execute("SELECT sql FROM sqlite_master WHERE type='table' AND name='goals'").fetchone()
    if row is None or normalized(row[0]) != normalized(GOALS_SCHEMA26):
        raise ValueError('requires schema 26: unexpected goals shape')
    for table, required in [
        ('sessions', {'id', 'parent_id', 'root_id', 'selected_branch_id', 'config', 'revision'}),
        ('messages', {'id', 'session_id', 'input_origin', 'delivery_kind', 'execution_kind'}),
        ('session_workspaces', {'session_id', 'project_id'}),
    ]:
        columns = {row[1] for row in c.execute(f'PRAGMA table_info({table})')}
        if not required <= columns:
            raise ValueError(f'requires schema 26: unexpected {table} shape')


def apply(c):
    # The durable change is the set of accepted JSON input_origin variants, not a
    # redundant Goal ledger or a rewritten copy of historical message payloads.
    validate_schema26(c)


def migrate(directory, write=False):
    with open_database(directory, False) as (_, c):
        if c.execute('PRAGMA user_version').fetchone()[0] == 26:
            validate_schema26(c)
    return migrate_database(directory, write, source_version=26, target_version=27,
                            apply_migration=apply)


if __name__ == '__main__':
    run_cli(migrate, __doc__)
