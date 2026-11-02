#!/usr/bin/env python3
"""Repair legacy Summary.context JSON in an otherwise schema-10 Ash database.

Preview: python3 scripts/repair-summary-context.py [--data-dir ~/.ash]
Repair:  stop Ash, then repeat with --apply. A SQLite backup is created first.
This is an explicit offline repair, not a migration from older schema versions.
"""

import argparse
import contextlib
import fcntl
import json
from pathlib import Path
import sqlite3
import sys
import uuid


def encode(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"))


def plan(connection):
    version = connection.execute("PRAGMA user_version").fetchone()[0]
    if version != 10:
        raise ValueError(f"unsupported schema {version}; this repair requires schema 10")
    schema = connection.execute(
        "SELECT sql FROM sqlite_master WHERE name='message_parts'"
    ).fetchone()[0]
    if "'context_baseline'" not in schema:
        raise ValueError("message_parts does not support context_baseline")
    repairs = []
    for part_id, message_id, position, payload in connection.execute(
        "SELECT id,message_id,position,payload FROM message_parts WHERE kind='summary'"
    ):
        body = json.loads(payload)
        progress = body["progress"]
        if "context" not in progress:
            continue
        if body["kind"] != "summary" or progress["kind"] != "finished":
            raise ValueError(f"unexpected legacy summary state: {part_id}")
        values = progress.pop("context")
        fields = {
            "instructions": "files", "skill_catalog": "entries",
            "active_skill": "skill", "mcp_catalog": "servers", "agents": "agents",
        }
        if not isinstance(values, list) or any(
            not isinstance(value, dict)
            or value.get("kind") not in fields
            or set(value) != {"kind", fields[value["kind"]]}
            for value in values
        ):
            raise ValueError(f"unsupported context shape: {part_id}")
        if set(progress) != {"kind", "text", "covered_through", "elapsed_seconds"}:
            raise ValueError(f"unexpected summary fields: {part_id}")
        baseline = {"kind": "context_baseline", "values": values}
        following = connection.execute(
            "SELECT kind,payload FROM message_parts WHERE message_id=? AND position>? "
            "ORDER BY position LIMIT 1", (message_id, position),
        ).fetchone()
        insert = True
        if following and following[0] == "context_baseline":
            if json.loads(following[1]) != baseline:
                raise ValueError(f"conflicting existing baseline after summary: {part_id}")
            insert = False
        repairs.append((part_id, message_id, encode(body), encode(baseline), insert))
    return repairs


def apply(connection, repairs):
    # Confirmed Parts are normally immutable. Suspend only their two guards
    # within this transaction, restoring their original definitions before commit.
    triggers = connection.execute(
        "SELECT name,sql FROM sqlite_master WHERE type='trigger' "
        "AND name IN ('message_part_insert','message_part_update')"
    ).fetchall()
    if len(triggers) != 2:
        raise ValueError("expected message Part guards are missing")
    for name, _ in triggers:
        connection.execute(f'DROP TRIGGER "{name}"')
    for part_id, message_id, payload, baseline, insert in repairs:
        position = connection.execute(
            "SELECT position FROM message_parts WHERE id=?", (part_id,)
        ).fetchone()[0]
        if insert:
            # Move in descending order to preserve UNIQUE(message_id,position).
            tail = connection.execute(
                "SELECT id,position FROM message_parts WHERE message_id=? "
                "AND position>? ORDER BY position DESC", (message_id, position),
            ).fetchall()
            for tail_id, tail_position in tail:
                connection.execute(
                    "UPDATE message_parts SET position=? WHERE id=?",
                    (tail_position + 1, tail_id),
                )
            connection.execute(
                "INSERT INTO message_parts "
                "(id,message_id,position,kind,payload,provider,covered_through) "
                "VALUES(?,?,?,'context_baseline',?,NULL,NULL)",
                (str(uuid.uuid4()), message_id, position + 1, baseline),
            )
        connection.execute(
            "UPDATE message_parts SET payload=? WHERE id=?", (payload, part_id),
        )
    for _, sql in triggers:
        connection.execute(sql)
    if plan(connection):
        raise ValueError("legacy summaries remain after repair")
    if connection.execute("PRAGMA foreign_key_check").fetchone():
        raise ValueError("foreign key check failed")
    if connection.execute("PRAGMA integrity_check").fetchone()[0] != "ok":
        raise ValueError("database integrity check failed")


def repair(directory, write=False):
    directory = Path(directory).expanduser().resolve()
    database = directory / "ash.sqlite3"
    with contextlib.ExitStack() as stack:
        if write:
            lock = stack.enter_context((directory / "ash.lock").open("a"))
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                raise ValueError("Ash is running; stop it before applying this repair") from None
        mode = "rw" if write else "ro"
        connection = sqlite3.connect(database.as_uri() + f"?mode={mode}", uri=True)
        stack.callback(connection.close)
        connection.execute("PRAGMA foreign_keys=ON")
        connection.execute("BEGIN")
        repairs = plan(connection)
        connection.rollback()
        print(f"Found {len(repairs)} legacy summaries.")
        if not write or not repairs:
            return None
        backup = database.with_name(f"ash.sqlite3.before-summary-repair-{uuid.uuid4().hex}.bak")
        with backup.open("xb"):
            backup.chmod(0o600)
        with contextlib.closing(sqlite3.connect(backup)) as destination:
            connection.backup(destination)
        print(f"Backup: {backup}")
        connection.execute("BEGIN IMMEDIATE")
        try:
            apply(connection, plan(connection))
            connection.commit()
        except Exception:
            connection.rollback()
            raise
        print("Repaired successfully; Part guards and database integrity verified.")
        return backup


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--data-dir", type=Path, default=Path.home() / ".ash")
    parser.add_argument("--apply", action="store_true", help="back up and apply the repair")
    args = parser.parse_args()
    try:
        repair(args.data_dir, args.apply)
    except (ValueError, OSError, sqlite3.Error, KeyError, TypeError) as error:
        print(f"Repair failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
