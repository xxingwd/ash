#!/usr/bin/env python3
"""Offline schema 11 → 12 migration. Preview by default; stop Ash before --apply."""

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


def preview(name, arguments, result, output=None):
    args = arguments if isinstance(arguments, dict) else {}
    description, resource, changes = "", None, None

    def text(key):
        value = args.get(key)
        return value if isinstance(value, str) else ""

    if name in ("read", "write", "edit"):
        path = text("path")
        description = path
        if path and len(path.encode()) <= 4096:
            resource = (
                {"kind": "edit", "path": path}
                if name == "edit"
                else {
                    "kind": "file",
                    "path": path,
                    "line": args.get("offset")
                    if type(args.get("offset")) is int and args["offset"] > 0
                    else None,
                    "limit": args.get("limit")
                    if type(args.get("limit")) is int and args["limit"] > 0
                    else None,
                    "read": name == "read",
                }
            )
        if name == "edit" and result and result["success"] and output:
            changes = output.get("changes")
    elif name == "webfetch":
        description = text("url")
        if (
            description.lower().startswith(("https://", "http://"))
            and len(description.encode()) <= 4096
        ):
            resource = {"kind": "url", "url": description}
    elif name == "bash":
        description = text("command")
    elif name in ("grep", "glob"):
        description = " · ".join(
            text(key)[:160]
            for key in ("pattern", "path", "include")
            if text(key) and text(key) != "."
        )
    elif name in (
        "create_agent",
        "send_message",
        "remove_agent",
        "cancel_request",
        "agent_status",
    ):
        description = text("message")
        session = args.get("session_id")
        if not session and result and result["targets"]:
            session = result["targets"][0]
        if session:
            try:
                resource = {"kind": "session", "session_id": str(uuid.UUID(session))}
            except (ValueError, TypeError, AttributeError):
                pass
    else:

        def value_text(value):
            if isinstance(value, list):
                return f"[{len(value)} 项]"
            if isinstance(value, dict):
                return "{…}"
            return value[:160] if isinstance(value, str) else encode(value)

        description = " · ".join(
            f"{key[:160]}: {value_text(value)}"
            for key, value in sorted(args.items())[:8]
        )
    return {
        "description": description[:160],
        "resource": resource,
        "changes": changes,
        "waiting_for_agent": name == "cancel_request"
        or (
            name in ("create_agent", "send_message")
            and args.get("reply_mode") == "sync"
        ),
    }


def split(body, result=None):
    progress = body["progress"]
    preparing = progress["kind"] == "preparing"
    arguments = progress.pop("input_text" if preparing else "input")
    progress["preview"] = preview(
        body["name"],
        None if preparing else arguments,
        progress.get("result"),
        result.get("Ok") if result else None,
    )
    return body, encode(arguments)


def apply(connection):
    with mutable_parts(connection, ("message_identity_update", "message_part_update")):
        connection.execute("ALTER TABLE message_parts ADD COLUMN input_payload TEXT")
        for part_id, payload, result in connection.execute(
            "SELECT id,payload,result_payload FROM message_parts WHERE kind='tool'"
        ):
            body, arguments = split(
                json.loads(payload), json.loads(result) if result else None
            )
            connection.execute(
                "UPDATE message_parts SET payload=?,input_payload=? WHERE id=?",
                (encode(body), arguments, part_id),
            )
        update_public_bytes(connection)


def migrate(directory, write=False):
    return migrate_database(
        directory, write, source_version=11, target_version=12, apply_migration=apply
    )


if __name__ == "__main__":
    run_cli(migrate, __doc__)
