"""A schema10 fixture, shared by version-specific migration tests."""

import importlib.util
import json
import sqlite3
import tempfile
from pathlib import Path

SCHEMA = (Path(__file__).parent / "fixtures/messages-schema10.sql").read_text()


def load_migration(version):
    path = Path(__file__).with_name(f"migrate-schema{version}.py")
    spec = importlib.util.spec_from_file_location(f"migrate_schema{version}", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class MigrationFixture:
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.path = Path(self.directory.name)
        self.connection = sqlite3.connect(self.path / "ash.sqlite3")
        self.addCleanup(self.connection.close)
        self.connection.executescript(
            "CREATE TABLE sessions(id TEXT PRIMARY KEY);" + SCHEMA
        )
        self.connection.execute("PRAGMA user_version=10")
        self.connection.execute("INSERT INTO sessions VALUES('s')")
        self.connection.execute(
            "INSERT INTO branches(id,session_id,request) VALUES('b','s','{}')"
        )
        self.connection.execute(
            "INSERT INTO messages(id,session_id,branch_id,depth,role,kind,execution_kind,started_at,created_at) VALUES('m','s','b',0,'assistant','normal','running','t','t')"
        )
        self.target = "11111111-1111-4111-8111-111111111111"
        image = {"Image": {"media_type": "image/png", "data": []}}
        self.result = {
            "Ok": {
                "text": json.dumps(
                    {"session_id": self.target, "output": "heavy" * 10000}
                ),
                "attachments": [image],
            }
        }
        self.body = {
            "kind": "tool",
            "name": "create_agent",
            "call_id": "c",
            "progress": {
                "kind": "finished",
                "input": {"message": "完整参数"},
                "result": self.result,
            },
        }
        self.connection.execute(
            "INSERT INTO message_parts VALUES('tool','m',0,'tool',?,'private',NULL)",
            (json.dumps(self.body),),
        )
        self.connection.execute(
            "INSERT INTO part_images VALUES('tool',0,?)", (b"history image",)
        )
        self.connection.execute(
            "UPDATE messages SET execution_kind='finished',finished_at='t',result='{}'"
        )
        self.connection.commit()
