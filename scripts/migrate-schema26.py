#!/usr/bin/env python3
"""Offline schema 25 -> 26: add root Session Goal facts. Stop Ash before --apply.

A Goal is a revisioned fact with a tombstone; it never grants scheduling or model
permission. This migration only adds the Goal table. Existing sessions, messages,
Bots, channels, workspaces, operation receipts and user files are not rewritten.
"""

from migration import migrate as migrate_database, open_database, run_cli

GOALS_SCHEMA26 = """CREATE TABLE goals(
 session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
 revision INTEGER NOT NULL CHECK(revision>0),
 goal TEXT CHECK(goal IS NULL OR json_valid(goal)),
 updated_by TEXT CHECK(updated_by IS NULL OR json_valid(updated_by))
);"""


def validate_schema25(c):
    if c.execute(
        "SELECT 1 FROM sqlite_master WHERE name='goals'"
    ).fetchone():
        raise ValueError("requires schema 25: goals already exists")
    columns = {row[1] for row in c.execute("PRAGMA table_info(sessions)")}
    required = {
        "id",
        "parent_id",
        "root_id",
        "config",
        "selected_branch_id",
        "revision",
    }
    if not required <= columns:
        raise ValueError("requires schema 25: unexpected sessions shape")


def apply(c):
    validate_schema25(c)
    c.execute(GOALS_SCHEMA26)


def migrate(directory, write=False):
    with open_database(directory, False) as (_, c):
        if c.execute("PRAGMA user_version").fetchone()[0] == 25:
            validate_schema25(c)
    return migrate_database(
        directory,
        write,
        source_version=25,
        target_version=26,
        apply_migration=apply,
    )


if __name__ == "__main__":
    run_cli(migrate, __doc__)