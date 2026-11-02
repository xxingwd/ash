#!/usr/bin/env python3
"""Offline schema 14 → 15: retire execution diffs; preserve them in the full backup."""

from migration import migrate as migrate_database, mutable_parts, run_cli


def apply(connection):
    connection.execute("DROP TABLE message_file_changes")
    with mutable_parts(connection, ("message_identity_update",)):
        connection.execute("""
            UPDATE messages SET public_bytes=1024
                +coalesce(length(CAST(result AS BLOB)),0)
                +coalesce((SELECT sum(length(CAST(payload AS BLOB))+160)
                    FROM message_parts WHERE message_id=messages.id
                    AND kind!='context_baseline'),0)
        """)


def migrate(directory, write=False):
    return migrate_database(directory, write, source_version=14, target_version=15,
                            apply_migration=apply)


if __name__ == "__main__":
    run_cli(migrate, __doc__)
