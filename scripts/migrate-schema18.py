#!/usr/bin/env python3
"""Offline schema 17 → 18: remove derived message byte counts and duplicate provenance.

The typed input_origin remains the sole provenance fact. A branch index supports
insertion-order debug pagination. Message identities, rowids, content, receipts
and relationships are unchanged. Stop Ash before --apply.
"""

import json

from migration import migrate as migrate_database, run_cli


SOURCE_FIELDS = {'agent': 'source', 'agent_finished': 'execution', 'request_cancelled': 'request'}


def apply(connection):
    # Refuse to discard provenance if an old duplicate disagrees with the fact.
    for message, source, origin in connection.execute(
        "SELECT id,source,input_origin FROM messages WHERE source IS NOT NULL "
        "OR json_extract(input_origin,'$.kind')!='user'"
    ):
        origin = json.loads(origin) if origin is not None else None
        field = SOURCE_FIELDS.get(origin['kind']) if origin is not None else None
        derived = origin[field] if field is not None else None
        if (json.loads(source) if source is not None else None) != derived:
            raise ValueError(f'message {message}: source and input_origin disagree')
    trigger, = connection.execute(
        "SELECT sql FROM sqlite_master WHERE type='trigger' AND name='message_identity_update'"
    ).fetchone()
    connection.execute('DROP TRIGGER message_identity_update')
    connection.execute('DROP INDEX messages_source')
    # DROP COLUMN preserves rowids, including gaps used by pagination cursors.
    connection.execute('ALTER TABLE messages DROP COLUMN source')
    connection.execute('ALTER TABLE messages DROP COLUMN public_bytes')
    connection.execute(trigger.replace(' OR NEW.source IS NOT OLD.source', ''))
    connection.execute('CREATE INDEX messages_branch ON messages(branch_id)')
    # Earlier schema 17 builds allowed this equivalent queue-index name.
    connection.execute('DROP INDEX IF EXISTS messages_active_queue')
    connection.execute("CREATE INDEX IF NOT EXISTS messages_startable_queue ON messages(branch_id,queue_order) "
                       "WHERE delivery_kind='queued' AND input_mode IN ('followup','steer')")


def migrate(directory, write=False):
    return migrate_database(directory, write, source_version=17, target_version=18,
                            apply_migration=apply)


if __name__ == '__main__':
    run_cli(migrate, __doc__)
