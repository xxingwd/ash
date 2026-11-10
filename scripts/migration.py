"""Shared IO for explicit, offline database migrations."""

import argparse
import contextlib
import fcntl
import json
import sqlite3
import uuid
from pathlib import Path


def encode(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"))


@contextlib.contextmanager
def open_database(directory, write):
    directory = Path(directory).expanduser().resolve()
    database = directory / "ash.sqlite3"
    with contextlib.ExitStack() as stack:
        if write:
            lock = stack.enter_context((directory / "ash.lock").open("a"))
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                raise ValueError("Ash is running; stop it before migration") from None
        connection = sqlite3.connect(
            database.as_uri() + ("?mode=rw" if write else "?mode=ro"), uri=True
        )
        stack.callback(connection.close)
        connection.execute("PRAGMA foreign_keys=ON")
        yield database, connection


def backup_database(connection, database, label):
    backup = database.with_name(f"ash.sqlite3.before-{label}-{uuid.uuid4().hex}.bak")
    backup.touch(mode=0o600, exist_ok=False)
    with contextlib.closing(sqlite3.connect(backup)) as destination:
        connection.backup(destination)
    print(f"Backup: {backup}")
    return backup


@contextlib.contextmanager
def checked_transaction(connection):
    connection.execute("BEGIN IMMEDIATE")
    try:
        yield
        if connection.execute("PRAGMA foreign_key_check").fetchone():
            raise ValueError("foreign key check failed")
        if connection.execute("PRAGMA integrity_check").fetchone()[0] != "ok":
            raise ValueError("database integrity check failed")
        connection.commit()
    except Exception:
        connection.rollback()
        raise


def migrate(directory, write=False, *, source_version, target_version, apply_migration, rebuild=False):
    with open_database(directory, write) as (database, connection):
        version = connection.execute("PRAGMA user_version").fetchone()[0]
        if version == target_version:
            print(f"Already schema {target_version}.")
            return None
        if version != source_version:
            raise ValueError(f"requires schema {source_version}; found {version}")
        count = connection.execute("SELECT count(*) FROM message_parts").fetchone()[0]
        print(
            f"Schema {source_version} → {target_version}: {count} Parts. Preview the version-specific migration before applying it."
        )
        if not write:
            return None
        backup = backup_database(connection, database, f"schema{target_version}")
        if rebuild:
            connection.execute("PRAGMA foreign_keys=OFF")
        with checked_transaction(connection):
            apply_migration(connection)
            connection.execute(f"PRAGMA user_version={target_version}")
        print("Migrated successfully.")
        return backup


@contextlib.contextmanager
def mutable_parts(connection, names):
    guards = connection.execute(
        "SELECT name,sql FROM sqlite_master WHERE type='trigger'"
    ).fetchall()
    guards = [(name, sql) for name, sql in guards if name in names]
    if {name for name, _ in guards} != set(names):
        raise ValueError("expected immutable message guards are missing")
    for name, _ in guards:
        connection.execute(f'DROP TRIGGER "{name}"')
    yield
    for _, sql in guards:
        connection.execute(sql)


def update_public_bytes(connection):
    connection.execute(
        "UPDATE messages SET public_bytes=1024+coalesce(length(CAST(result AS BLOB)),0)"
    )
    connection.execute("""
        UPDATE messages SET public_bytes=public_bytes+coalesce((
            SELECT sum(length(CAST(payload AS BLOB))+160) FROM message_parts
            WHERE message_id=messages.id AND kind!='context_baseline'
        ),0)
    """)
    connection.execute("""
        UPDATE messages SET public_bytes=public_bytes+coalesce((
            SELECT sum(6*length(CAST(path AS BLOB))+
                6*coalesce(length(CAST(previous_path AS BLOB)),0)+length(stats)+256)
            FROM (SELECT path,previous_path,stats FROM message_file_changes
                WHERE message_id=messages.id ORDER BY position LIMIT 500)
        ),0)
    """)


def run_cli(migration, description):
    parser = argparse.ArgumentParser(description=description)
    parser.add_argument("--data-dir", type=Path, default=Path.home() / ".ash")
    parser.add_argument("--apply", action="store_true")
    args = parser.parse_args()
    try:
        migration(args.data_dir, args.apply)
    except (ValueError, sqlite3.Error) as error:
        parser.exit(1, f"{error}\n")
