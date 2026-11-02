#!/usr/bin/env python3
"""Offline schema 12 → 13 migration. Preview by default; stop Ash before --apply."""

import json

from migration import (
    encode,
    mutable_parts,
    run_cli,
    update_public_bytes,
)
from migration import (
    migrate as migrate_database,
)


def apply(connection):
    with mutable_parts(connection, ("message_identity_update", "message_part_update")):
        rows = connection.execute(
            "SELECT id,payload,result_payload FROM message_parts "
            "WHERE kind IN ('tool','reasoning')"
        )
        for part_id, payload, result in rows:
            body = json.loads(payload)
            if body["kind"] == "reasoning":
                body["finished"] = True
            else:
                progress = body["progress"]
                changes = None
                if progress["kind"] == "finished":
                    progress["result"].pop("targets")
                    output = json.loads(result).get("Ok")
                    if output is not None:
                        changes = output.get("changes")
                progress["preview"]["changes"] = changes
            connection.execute(
                "UPDATE message_parts SET payload=? WHERE id=?", (encode(body), part_id)
            )
        update_public_bytes(connection)


def migrate(directory, write=False):
    return migrate_database(
        directory, write, source_version=12, target_version=13, apply_migration=apply
    )


if __name__ == "__main__":
    run_cli(migrate, __doc__)
