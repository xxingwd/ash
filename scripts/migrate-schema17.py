#!/usr/bin/env python3
"""Offline schema 16 → 17: migrate input delivery modes. Stop Ash before --apply."""

from pathlib import Path

from migration import migrate as migrate_database, run_cli

SCHEMA16 = (Path(__file__).parent / "fixtures/messages-schema16.sql").read_text()
OLD_MODE = "input_mode TEXT NOT NULL DEFAULT 'active' CHECK(input_mode IN ('active','passive'))"
NEW_MODE = "input_mode TEXT NOT NULL DEFAULT 'followup' CHECK(input_mode IN ('followup','steer','inject')),\n    steer_by TEXT"
OLD_QUEUE = "delivery_kind='queued' AND input_mode='active'"
NEW_QUEUE = "delivery_kind='queued' AND input_mode IN ('followup','steer')"


def apply(connection):
    # Rebuild only messages, preserving rowids (the debug index uses insertion order)
    # and every identity, Part, receipt and relationship. Foreign keys are checked
    # before commit by the shared migration runner.
    start = SCHEMA16.index('CREATE TABLE messages (')
    end = SCHEMA16.index('\nCREATE INDEX messages_children', start)
    table_sql = SCHEMA16[start:end].replace(OLD_MODE, NEW_MODE)
    objects = connection.execute(
        "SELECT type,name,sql FROM sqlite_master WHERE tbl_name='messages' AND sql IS NOT NULL AND type IN ('index','trigger')"
    ).fetchall()
    columns = [row[1] for row in connection.execute('PRAGMA table_info(messages)')]
    names = ','.join(f'"{name}"' for name in columns)
    values = ','.join("CASE input_mode WHEN 'active' THEN 'steer' WHEN 'passive' THEN 'inject' END"
                      if name == 'input_mode' else f'"{name}"' for name in columns)
    connection.execute('CREATE TEMP TABLE saved_messages AS SELECT rowid AS saved_rowid,* FROM messages')
    connection.execute('DROP TABLE messages')
    connection.execute(table_sql)
    connection.execute(f'INSERT INTO messages(rowid,{names}) SELECT saved_rowid,{values} FROM saved_messages')
    for _, name, sql in objects:
        if name == 'messages_active_queue':
            if OLD_QUEUE not in sql:
                raise ValueError('unexpected active queue index')
            sql = sql.replace(name, 'messages_startable_queue').replace(OLD_QUEUE, NEW_QUEUE)
        connection.execute(sql)
    connection.execute('CREATE INDEX messages_steer_by ON messages(steer_by) WHERE steer_by IS NOT NULL')
    connection.execute('DROP TABLE saved_messages')


def migrate(directory, write=False):
    return migrate_database(directory, write, source_version=16, target_version=17,
                            apply_migration=apply, rebuild=True)


if __name__ == '__main__':
    run_cli(migrate, __doc__)
