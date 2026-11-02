#!/usr/bin/env python3
"""Offline schema 13 → 14: typed inputs and execution receipts. Preview by default."""

import json
import re
import sqlite3
import uuid
from pathlib import Path

from migration import encode, migrate as migrate_database, run_cli, update_public_bytes

SCHEMA = (Path(__file__).parents[1] / "crates/ash-app/src/storage/messages.sql").read_text()
TABLES = ("branches", "messages", "message_parts", "part_images", "agent_creations", "message_file_changes")
RESULT = re.compile(r'<agent_result request_id="([0-9a-f-]{36})" status=\'(.*)\'>\Z', re.DOTALL)


def statements(script):
    statement = ""
    for line in script.splitlines(keepends=True):
        statement += line
        if sqlite3.complete_statement(statement):
            yield statement
            statement = ""
    if statement.strip():
        raise ValueError("incomplete schema")


def reference(value):
    if not isinstance(value, dict) or set(value) != {"session_id", "message_id", "part_id"}:
        raise ValueError("invalid provenance reference")
    for key in ("session_id", "message_id"):
        uuid.UUID(value[key])
    if value["part_id"] is not None:
        uuid.UUID(value["part_id"])
    return value


def message_input(c, message):
    content = []
    for part_id, kind, payload in c.execute(
        "SELECT id,kind,payload FROM message_parts WHERE message_id=? ORDER BY position", (message,)
    ):
        body = json.loads(payload)
        if kind == "text":
            content.append({"Text": body["text"]})
        elif kind == "image":
            data, = c.execute("SELECT data FROM part_images WHERE part_id=? AND position=0", (part_id,)).fetchone()
            content.append({"Image": {"media_type": body["media_type"], "data": list(data)}})
        else:
            raise ValueError("non-input content in received message")
    return {"content": content}


def restore_images(c, part_id, output):
    images = iter(c.execute("SELECT media_type,data FROM part_images WHERE part_id=? ORDER BY position", (part_id,)))
    def restore(content):
        for item in content:
            if "Image" in item:
                media_type, data = next(images)
                if item["Image"]["media_type"] != media_type:
                    raise ValueError("image media type mismatch")
                item["Image"]["data"] = list(data)
    restore(output["attachments"])
    attachment_count = sum("Image" in item for item in output["attachments"])
    for message in output.get("messages", []):
        restore(message["input"]["content"])
    if next(images, None) is not None:
        raise ValueError("unexpected nested image")
    return attachment_count


def receipts(c):
    # Insert after the complete tool batch, so every call/result pair stays closed.
    for owner, in c.execute("SELECT id FROM messages WHERE role!='user'").fetchall():
        rows = c.execute("SELECT * FROM message_parts WHERE message_id=? ORDER BY position", (owner,)).fetchall()
        position = 0
        pending = []
        for index, row in enumerate(rows):
            row = dict(row)
            body = json.loads(row["payload"])
            if row["kind"] == "summary" and body["progress"]["kind"] == "finished":
                body["progress"]["covered_part"] = None
            if row["kind"] == "tool" and row["result_payload"]:
                result = json.loads(row["result_payload"])
                output = result.get("Ok")
                if output is not None:
                    attachment_count = restore_images(c, row["id"], output)
                    received = output.pop("messages", [])
                    for item in received:
                        local = c.execute("SELECT * FROM messages WHERE id=?", (item["message_id"],)).fetchone()
                        if local is None:
                            raise ValueError(f"tool {row['id']}: missing received input {item['message_id']}")
                        owner_session = c.execute("SELECT session_id,branch_id FROM messages WHERE id=?", (owner,)).fetchone()
                        source = json.loads(local["source"]) if local["source"] else None
                        if (local["session_id"] != owner_session["session_id"] or local["branch_id"] != owner_session["branch_id"]
                            or local["delivery_kind"] != "consumed" or local["delivery_by"] != owner or local["delivery_part"] != row["id"]
                            or source is None or source["session_id"] != item["session_id"]
                            or message_input(c, item["message_id"]) != item["input"]):
                            raise ValueError(f"tool {row['id']}, input {item['message_id']}: received content or consumption relationship mismatch")
                    if received:
                        pending.extend(item["message_id"] for item in received)
                        # The canonical input retains its original images; remove only duplicated blobs.
                        c.execute("DELETE FROM part_images WHERE part_id=? AND position>=?", (row["id"], attachment_count))
                    # Binary attachments remain in part_images.
                    for item in output["attachments"]:
                        if "Image" in item:
                            item["Image"]["data"] = []
                    row["result_payload"] = encode(result)
            row["position"] = position
            row["payload"] = encode(body)
            c.execute("UPDATE message_parts SET position=?,payload=?,result_payload=? WHERE id=?", (position, row["payload"], row["result_payload"], row["id"]))
            position += 1
            next_is_tool = index + 1 < len(rows) and rows[index + 1]["kind"] == "tool"
            if pending and not next_is_tool:
                pending.sort(key=lambda value: c.execute("SELECT queue_order FROM messages WHERE id=?", (value,)).fetchone()[0])
                receipt_id = str(uuid.uuid5(uuid.NAMESPACE_OID, f"ash.legacy_received/{owner}/{row['id']}"))
                c.execute("INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?,?,?,'received',?)", (receipt_id, owner, position, encode({"kind": "received", "input_ids": pending})))
                for value in pending:
                    c.execute("UPDATE messages SET delivery_part=? WHERE id=?", (receipt_id, value))
                position += 1
                pending = []


def result_status(value):
    if not isinstance(value, dict):
        raise ValueError("invalid legacy result")
    kind = value.get("kind")
    if kind in ("yielded", "cancelled", "interrupted", "truncated") and set(value) == {"kind"}:
        return value
    if set(value) == {"kind", "detail"}:
        detail = value["detail"]
        if kind == "failed" and isinstance(detail, str):
            return value
        if kind == "stopped" and (
            detail in ("EndTurn", "MaxTokens")
            or isinstance(detail, dict) and set(detail) == {"Other"} and isinstance(detail["Other"], str)
        ):
            return value
    raise ValueError("invalid legacy result")


def origins(c):
    routes = {row["notification_id"]: dict(row) for row in c.execute("SELECT * FROM legacy_agent_requests")}
    for row in c.execute("SELECT * FROM messages WHERE role='user'").fetchall():
        source = reference(json.loads(row["source"])) if row["source"] else None
        origin, mode = {"kind": "user"}, "active"
        if source is not None:
            origin = {"kind": "agent", "source": source}
            # Ordinary tool-originated sends always carry a tool Part reference.
            if source["part_id"] is None:
                parts = c.execute("SELECT id,payload FROM message_parts WHERE message_id=? ORDER BY position", (row["id"],)).fetchall()
                first = json.loads(parts[0]["payload"]) if parts else {}
                last = json.loads(parts[-1]["payload"]) if parts else {}
                envelope = RESULT.fullmatch(first.get("text", ""))
                reply = reference(json.loads(row["reply_to"])) if row["reply_to"] else None
                if not envelope or last != {"kind": "text", "text": "</agent_result>"} or reply is None or reply["part_id"] is not None or reply["session_id"] != source["session_id"] or envelope[1] != reply["message_id"]:
                    raise ValueError(f"input {row['id']}: unrecognized host-originated legacy input")
                try:
                    result = result_status(json.loads(envelope[2]))
                except ValueError as error:
                    raise ValueError(f"input {row['id']}: {error}") from error
                route = routes.get(row["id"])
                if route is not None and (json.loads(route["result"]) != result or route["target_session"] != source["session_id"] or route["input_id"] != reply["message_id"] or (route["execution_id"] or route["input_id"]) != source["message_id"]):
                    raise ValueError("legacy route and notice disagree")
                if source["message_id"] == reply["message_id"]:
                    if result != {"kind": "cancelled"}:
                        raise ValueError("pre-execution result must be cancellation")
                    origin = {"kind": "request_cancelled", "request": reply}
                else:
                    origin = {"kind": "agent_finished", "execution": source, "result": result}
                mode = "passive"
                # Keep identities and order; only the obsolete host envelope is removed.
                for part in (parts[0], parts[-1]):
                    c.execute("UPDATE message_parts SET payload=? WHERE id=?", (encode({"kind": "text", "text": ""}), part["id"]))
            else:
                # All legacy requests actively started their target, irrespective of reply mode.
                mode = "active"
        c.execute("UPDATE messages SET input_mode=?,input_origin=? WHERE id=?", (mode, encode(origin), row["id"]))


def apply(c):
    c.row_factory = sqlite3.Row
    for table in (*TABLES, "agent_requests"):
        c.execute(f"CREATE TEMP TABLE legacy_{table} AS SELECT * FROM {table}")
    for table in reversed((*TABLES, "agent_requests")):
        c.execute(f"DROP TABLE {table}")
    for statement in statements(SCHEMA):
        c.execute(statement)
    guards = c.execute("SELECT name,sql FROM sqlite_master WHERE type='trigger' AND tbl_name IN ('messages','message_parts','part_images','message_file_changes')").fetchall()
    for name, _ in guards:
        c.execute(f'DROP TRIGGER "{name}"')
    for table in TABLES:
        columns = [row[1] for row in c.execute(f"PRAGMA table_info(legacy_{table})")]
        names = ','.join(columns)
        if table == "messages":
            c.execute(f"INSERT INTO {table}({names},input_origin) SELECT {names},CASE WHEN role='user' THEN '{{\"kind\":\"user\"}}' ELSE NULL END FROM legacy_{table}")
        else:
            c.execute(f"INSERT INTO {table}({names}) SELECT {names} FROM legacy_{table}")
    # Avoid unique-position collisions while adding receipts between old Parts.
    c.execute("UPDATE message_parts SET position=position+1000000000 WHERE message_id IN (SELECT id FROM messages WHERE role!='user')")
    receipts(c)
    # Every consumed input must now point to exactly one local receipt.
    for row in c.execute("SELECT id,session_id,branch_id,delivery_by,delivery_part FROM messages WHERE delivery_kind='consumed'").fetchall():
        receipt = c.execute("SELECT p.kind,p.payload,m.session_id,m.branch_id,p.message_id FROM message_parts p JOIN messages m ON m.id=p.message_id WHERE p.id=?", (row["delivery_part"],)).fetchone()
        if (receipt is None or receipt["kind"] != "received"
            or receipt["message_id"] != row["delivery_by"]
            or receipt["session_id"] != row["session_id"] or receipt["branch_id"] != row["branch_id"]
            or json.loads(receipt["payload"])["input_ids"].count(row["id"]) != 1):
            raise ValueError(f"input {row['id']}: invalid consumed receipt")
    origins(c)
    update_public_bytes(c)
    for _, sql in guards:
        c.execute(sql)
    for table in (*TABLES, "agent_requests"):
        c.execute(f"DROP TABLE legacy_{table}")


def migrate(directory, write=False):
    return migrate_database(directory, write, source_version=13, target_version=14, apply_migration=apply, rebuild=True)


if __name__ == "__main__":
    run_cli(migrate, __doc__)
