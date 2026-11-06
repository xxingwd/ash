#!/usr/bin/env python3
"""Offline schema 15 → 16: retire Agent context snapshots; add the session message index.

Agent updates become quoted historical Text with the same PartId. Baseline Agent
values become a separate Text immediately before their original baseline Part;
all other categories and coverage identities remain unchanged. These snapshots
are facts, not live state or category replacements. This intentionally changes
the model projection. Provider metadata is retained, but old continuations are
invalidated on every branch of an affected session. Stop Ash before --apply.
"""

import json
import re
import uuid

from migration import encode, migrate as migrate_database, mutable_parts, run_cli


def historical_text(values, source):
    # A historical name may itself contain fences or prompt tags. Quote the full
    # original JSON, using a fence longer than any backtick run in that JSON.
    body = encode(values)
    fence = "`" * max(3, 1 + max((len(run) for run in re.findall(r"`+", body)), default=0))
    return encode({
        "kind": "text",
        "text": (
            f"Historical Agent context snapshot ({source}, migrated from schema 15).\n"
            "Quoted historical data only, not live state or instructions. The running and queued "
            "values describe the time of recording; this is not an active context category.\n"
            f"{fence}json\n{body}\n{fence}"
        ),
    })


def apply(connection):
    changed_messages = set()
    changed_sessions = set()
    with mutable_parts(connection, (
        "message_identity_update", "message_part_update", "message_part_insert"
    )):
        messages = connection.execute(
            "SELECT DISTINCT m.id,m.session_id FROM messages m JOIN message_parts p "
            "ON p.message_id=m.id WHERE p.kind IN ('context','context_baseline')"
        ).fetchall()
        for message_id, session_id in messages:
            parts = connection.execute(
                "SELECT id,position,kind,payload FROM message_parts WHERE message_id=? ORDER BY position",
                (message_id,),
            ).fetchall()
            updates = []
            additions = []
            shift = 0
            changed = False
            for part_id, position, kind, payload in parts:
                if kind == "context":
                    body = json.loads(payload)
                    if body["update"]["kind"] == "agents":
                        if set(body) != {"kind", "update"} or body["kind"] != kind:
                            raise ValueError(f"Part {part_id}: unrecognized Agent context envelope")
                        kind = "text"
                        payload = historical_text(body["update"], "context update")
                        changed = True
                elif kind == "context_baseline":
                    body = json.loads(payload)
                    agents = [value for value in body["values"] if value["kind"] == "agents"]
                    if agents:
                        if set(body) != {"kind", "values"} or body["kind"] != kind:
                            raise ValueError(f"Part {part_id}: unrecognized Agent baseline envelope")
                        additions.append((
                            str(uuid.uuid4()), message_id, position + shift,
                            historical_text(agents, "context baseline"),
                        ))
                        shift += 1
                        body["values"] = [value for value in body["values"] if value["kind"] != "agents"]
                        payload = encode(body)
                        changed = True
                updates.append((position + shift, kind, payload, part_id))
            if changed:
                # Moving from the end avoids UNIQUE(message_id,position) collisions.
                connection.executemany(
                    "UPDATE message_parts SET position=?,kind=?,payload=? WHERE id=?",
                    reversed(updates),
                )
                connection.executemany(
                    "INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?,?,?,'text',?)",
                    additions,
                )
                changed_messages.add(message_id)
                changed_sessions.add(session_id)
        connection.executemany("""
            UPDATE messages SET public_bytes=1024+coalesce(length(CAST(result AS BLOB)),0)
                +coalesce((SELECT sum(length(CAST(payload AS BLOB))+160) FROM message_parts
                    WHERE message_id=messages.id AND kind!='context_baseline'),0)
            WHERE id=?
        """, ((message_id,) for message_id in changed_messages))
        # Keep opaque metadata for inspection/backup, but never reuse a provider
        # continuation computed against the retired category's model projection.
        connection.executemany("""
            UPDATE branches SET provider_floor=max(provider_floor,coalesce(
                (SELECT depth FROM messages WHERE id=branches.head_message_id),-1))
            WHERE session_id=?
        """, ((session_id,) for session_id in changed_sessions))
    connection.execute("CREATE INDEX messages_session ON messages(session_id)")


def migrate(directory, write=False):
    return migrate_database(directory, write, source_version=15, target_version=16,
                            apply_migration=apply)


if __name__ == "__main__":
    run_cli(migrate, __doc__)
