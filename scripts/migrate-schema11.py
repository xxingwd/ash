#!/usr/bin/env python3
"""Offline schema 10 → 11 migration. Preview by default; stop Ash before --apply."""

import json
import uuid

from migration import (
    encode,
    mutable_parts,
    run_cli,
    update_public_bytes,
)
from migration import (
    migrate as migrate_database,
)


def split(body):
    """Keep public arguments; move only the result and derive its navigation summary."""
    result = None
    images = []
    if body["kind"] == "image":
        images.append(body["media_type"])
        body.pop("data")
    if body["kind"] == "tool" and body["progress"]["kind"] == "finished":
        result = body["progress"]["result"]
        output = result.get("Ok")
        targets = set()
        if output is not None:
            for content in output["attachments"] + [
                content
                for message in output.get("messages", [])
                for content in message["input"]["content"]
            ]:
                if "Image" in content:
                    images.append(content["Image"]["media_type"])
            targets.update(
                message["session_id"] for message in output.get("messages", [])
            )
            if body["name"] in ("create_agent", "send_message"):
                try:
                    destination = json.loads(output["text"])
                    targets.add(str(uuid.UUID(destination["session_id"])))
                except (ValueError, TypeError, KeyError):
                    pass
        body["progress"]["result"] = {
            "success": "Ok" in result,
            "targets": sorted(targets),
        }
    if body["kind"] == "summary" and "context" in body["progress"]:
        raise ValueError(
            "repair legacy Summary.context with repair-summary-context.py first"
        )
    return body, result, images


def apply(connection):
    with mutable_parts(
        connection,
        ("message_identity_update", "message_part_update", "part_image_update"),
    ):
        connection.execute("ALTER TABLE message_parts ADD COLUMN result_payload TEXT")
        connection.execute(
            "ALTER TABLE part_images ADD COLUMN media_type TEXT NOT NULL DEFAULT ''"
        )
        connection.execute(
            "ALTER TABLE messages ADD COLUMN public_bytes INTEGER NOT NULL DEFAULT 1024 CHECK(public_bytes>=0)"
        )
        # Stream rows: never retain a second copy of the database in memory.
        for part_id, message_id, payload in connection.execute(
            "SELECT id,message_id,payload FROM message_parts"
        ):
            body, result, images = split(json.loads(payload))
            payload = encode(body)
            connection.execute(
                "UPDATE message_parts SET payload=?,result_payload=? WHERE id=?",
                (payload, None if result is None else encode(result), part_id),
            )
            positions = [
                row[0]
                for row in connection.execute(
                    "SELECT position FROM part_images WHERE part_id=? ORDER BY position",
                    (part_id,),
                )
            ]
            if positions != list(range(len(images))):
                raise ValueError(f"image ownership/count mismatch in Part {part_id}")
            for position, media_type in enumerate(images):
                connection.execute(
                    "UPDATE part_images SET media_type=? WHERE part_id=? AND position=?",
                    (media_type, part_id, position),
                )
        update_public_bytes(connection)


def migrate(directory, write=False):
    return migrate_database(
        directory, write, source_version=10, target_version=11, apply_migration=apply
    )


if __name__ == "__main__":
    run_cli(migrate, __doc__)
