"""Fixtures shared by offline migration and repair tests."""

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


def seed_withdrawn_promotions(connection):
    """Schema18/19 histories with stale promotions and unrelated delivery states."""
    connection.execute('PRAGMA foreign_keys=ON')
    targets = []
    for session in ('original', 'copy'):
        branch, finished, running = (f'{session}-{suffix}' for suffix in ('b', 'finished', 'running'))
        origin = None if session == 'original' else json.dumps({'kind': 'copy', 'source': 'original'})
        connection.execute(
            "INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,origin,created_at,updated_at) VALUES(?,'z',?,?,?,'{}',?,'t','t')",
            (session, session, branch, session, origin),
        )
        connection.execute("INSERT INTO branches(id,session_id,request) VALUES(?,?,'{}')", (branch, session))
        connection.execute(
            "INSERT INTO messages(id,session_id,branch_id,depth,role,kind,execution_kind,started_at,created_at) VALUES(?,?,?,0,'assistant','normal','running','t','t')",
            (finished, session, branch),
        )
        receipt = f'{session}-receipt'
        connection.execute(
            "INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?,?,0,'received',?)",
            (receipt, finished, json.dumps({'kind': 'received', 'input_ids': [f'{session}-consumed']})),
        )
        connection.execute(
            "UPDATE messages SET execution_kind='finished',finished_at='t',result='{}' WHERE id=?", (finished,)
        )
        connection.execute(
            "INSERT INTO messages(id,session_id,branch_id,parent_id,depth,role,kind,execution_kind,started_at,created_at) VALUES(?,?,?,?,1,'assistant','normal','running','t','t')",
            (running, session, branch, finished),
        )
        for order, (suffix, mode, delivery, promotion) in enumerate([
            ('withdrawn-finished', 'followup', 'withdrawn', finished),
            ('withdrawn-running', 'followup', 'withdrawn', running),
            ('queued-finished', 'followup', 'queued', finished),
            ('queued-running', 'followup', 'queued', running),
            ('consumed', 'followup', 'consumed', finished),
            ('explicit-steer', 'steer', 'withdrawn', finished),
            ('explicit-inject', 'inject', 'withdrawn', running),
            ('unpromoted', 'followup', 'withdrawn', None),
            ('claimed', 'followup', 'claimed', finished),
        ], 1):
            message = f'{session}-{suffix}'
            connection.execute(
                "INSERT INTO messages(id,session_id,branch_id,role,kind,queue_order,input_mode,input_origin,delivery_kind,reply_to,created_at) VALUES(?,?,?,'user','normal',?,?,?, 'queued',?,'t')",
                (message, session, branch, order, mode, json.dumps({'kind': 'user'}),
                 json.dumps({'session_id': session, 'message_id': finished, 'part_id': None})),
            )
            part = f'{message}-image'
            connection.execute(
                "INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?,?,0,'image',?)",
                (part, message, json.dumps({'kind': 'image', 'media_type': 'image/png', 'data': [], 'alt': None})),
            )
            connection.execute("INSERT INTO part_images VALUES(?,0,?,'image/png')", (part, b'preserved image'))
            connection.execute(
                'UPDATE messages SET steer_by=?,delivery_kind=?,delivery_at=?,delivery_by=?,delivery_part=?,depth=? WHERE id=?',
                (promotion, delivery, 't' if delivery == 'withdrawn' else None,
                 finished if delivery in ('consumed', 'claimed') else None,
                 receipt if delivery == 'consumed' else None, 0 if delivery == 'claimed' else None, message),
            )
            if suffix.startswith('withdrawn-'):
                targets.append(message)
        connection.execute('UPDATE branches SET head_message_id=?,next_queue=10 WHERE id=?', (running, branch))
    connection.commit()
    return targets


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
