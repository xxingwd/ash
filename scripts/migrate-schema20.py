#!/usr/bin/env python3
"""Offline schema 19 → 20: convert context and invalidate old continuations.

Reconstruct frozen context bodies from stored typed observations. Historical
system/environment/inner response boundaries are unknown, explicitly labelled in
each baseline. Append a continuation reset at each assistant execution boundary;
provider payloads remain preserved as historical data. This is a compatibility
conversion, not byte-identical prompt replay. No current files or environment are
used as historical facts. Stop Ash before --apply.
"""

import json
import subprocess
import uuid
from pathlib import Path

from migration import encode, migrate as migrate_database, run_cli

ROOT = Path(__file__).resolve().parent.parent


def convert_context(payloads):
    built = subprocess.run(
        ['cargo', 'build', '-q', '-p', 'ash-core', '--example', 'migrate_context20',
         '--message-format=json'], cwd=ROOT, capture_output=True, text=True, check=True)
    artifacts = [json.loads(line) for line in built.stdout.splitlines()]
    executable = next(item['executable'] for item in artifacts
                      if item.get('reason') == 'compiler-artifact'
                      and item.get('target', {}).get('name') == 'migrate_context20'
                      and item.get('executable'))
    converted = subprocess.run([executable], input=''.join(p + '\n' for p in payloads),
                               capture_output=True, text=True, check=True)
    return converted.stdout.splitlines()


def apply(connection):
    parts = connection.execute(
        "SELECT id,payload FROM message_parts WHERE kind IN ('context','context_baseline') ORDER BY rowid"
    ).fetchall()
    converted = convert_context([payload for _, payload in parts])
    if len(converted) != len(parts):
        raise ValueError('context converter returned an incomplete result')
    # Rebuild only this table, preserving rowids, identities and all incoming FKs.
    schema, = connection.execute(
        "SELECT sql FROM sqlite_master WHERE type='table' AND name='message_parts'").fetchone()
    old = "'context_baseline','received'"
    if old not in schema:
        raise ValueError('unrecognized schema 19 message_parts constraint')
    schema = schema.replace(old, old + ",'response_end','continuation_reset'")
    objects = connection.execute(
        "SELECT sql FROM sqlite_master WHERE (tbl_name='message_parts' AND type='index') "
        "OR type='trigger'").fetchall()
    objects = [(sql,) for sql, in objects if sql is not None]
    for name, in connection.execute(
            "SELECT name FROM sqlite_master WHERE type='trigger'").fetchall():
        connection.execute(f'DROP TRIGGER "{name}"')
    connection.execute(schema.replace('message_parts', 'message_parts_schema20', 1))
    connection.execute('INSERT INTO message_parts_schema20(rowid,id,message_id,position,kind,payload,result_payload,input_payload,provider,covered_through) SELECT rowid,* FROM message_parts')
    connection.execute('DROP TABLE message_parts')
    connection.execute('ALTER TABLE message_parts_schema20 RENAME TO message_parts')
    connection.executemany('UPDATE message_parts SET payload=? WHERE id=?',
                           ((payload, part_id) for (part_id, _), payload in zip(parts, converted)))
    # Only execution boundaries are known; do not invent old model response ends.
    executions = connection.execute(
        "SELECT id FROM messages WHERE execution_kind IS NOT NULL").fetchall()
    for message_id, in executions:
        position, = connection.execute(
            'SELECT coalesce(max(position),-1)+1 FROM message_parts WHERE message_id=?',
            (message_id,)).fetchone()
        connection.execute(
            "INSERT INTO message_parts(id,message_id,position,kind,payload) "
            "VALUES(?,?,?,'continuation_reset',?)",
            (str(uuid.uuid4()), message_id, position, encode({'kind': 'continuation_reset'})))
    for sql, in objects:
        connection.execute(sql)


def migrate(directory, write=False):
    return migrate_database(directory, write, source_version=19, target_version=20,
                            apply_migration=apply, rebuild=True)


if __name__ == '__main__':
    run_cli(migrate, __doc__)
