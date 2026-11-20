"""Build an empty *test-only* database by running the real historical migration chain."""
import sqlite3
import sys
from pathlib import Path

root = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(root / "scripts"))
from migration_fixture import load_migration
from test_migrate_schema21 import APP_SCHEMA, MESSAGES_SCHEMA

directory = Path(sys.argv[1])
database = directory / "ash.sqlite3"
if database.exists():
    raise SystemExit("fixture database must not exist")
(directory / "ash.lock").touch(exist_ok=False)
with sqlite3.connect(database) as db:
    db.executescript(APP_SCHEMA + MESSAGES_SCHEMA + load_migration(22).BOTS_SCHEMA21)
    db.execute("PRAGMA foreign_keys=ON")
    db.execute("PRAGMA user_version=21")
    for version in range(22, 28):
        migration = load_migration(version)
        if version == 25:
            migration.apply(db, True)
        else:
            migration.apply(db)
        db.execute(f"PRAGMA user_version={version}")
        db.commit()
