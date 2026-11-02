import contextlib
import io
import json
import sqlite3
import unittest
import uuid
from migration_fixture import MigrationFixture, load_migration

migration = load_migration(14)


class InputMigrationTests(MigrationFixture, unittest.TestCase):
    def setUp(self):
        super().setUp()
        with contextlib.redirect_stdout(io.StringIO()):
            for version in (11, 12, 13):
                load_migration(version).migrate(self.path, True)

    def migrate(self, write=True):
        with contextlib.redirect_stdout(io.StringIO()):
            return migration.migrate(self.path, write)

    def notice(self, cancelled=False, malformed=False):
        message = str(uuid.uuid4())
        request = str(uuid.uuid4())
        source = {"session_id": str(uuid.uuid4()), "message_id": request if cancelled else str(uuid.uuid4()), "part_id": None}
        reply = {**source, "message_id": request}
        result = {"kind": "cancelled"} if cancelled else {"kind": "stopped", "detail": "EndTurn"}
        self.connection.execute("INSERT INTO messages(id,session_id,branch_id,role,kind,source,reply_to,queue_order,delivery_kind,created_at) VALUES(?,'s','b','user','normal',?,?,1,'queued','t')", (message, json.dumps(source), json.dumps(reply)))
        envelope = f'<agent_result request_id="{request}" status=\'{json.dumps(result, separators=(",", ":"))}\'>'
        for position, text in enumerate((envelope if not malformed else 'bad envelope', 'kept text', '</agent_result>')):
            self.connection.execute("INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?,?,?,'text',?)", (str(uuid.uuid4()), message, position, json.dumps({"kind": "text", "text": text})))
        self.connection.commit()
        return message, source, result

    def received_input(self, mismatch=False):
        message, text_part, image_part = (str(uuid.uuid4()) for _ in range(3))
        source = {"session_id": str(uuid.uuid4()), "message_id": str(uuid.uuid4()), "part_id": str(uuid.uuid4())}
        c = self.connection
        # Construct a valid old running execution and queue its canonical input first.
        c.execute("INSERT INTO messages(id,session_id,branch_id,depth,role,kind,execution_kind,started_at,created_at) VALUES('receiver','s','b',0,'assistant','normal','running','t','t')")
        c.execute("INSERT INTO messages(id,session_id,branch_id,role,kind,source,queue_order,delivery_kind,created_at) VALUES(?,'s','b','user','normal',?,2,'queued','t')", (message, json.dumps(source)))
        c.execute("INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?,?,0,'text',?)", (text_part, message, json.dumps({"kind": "text", "text": "report"})))
        c.execute("INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?,?,1,'image',?)", (image_part, message, json.dumps({"kind": "image", "media_type": "image/png", "data": []})))
        c.execute("INSERT INTO part_images VALUES(?,0,?,'image/png')", (image_part, b"canonical image"))
        image = {"Image": {"media_type": "image/png", "data": []}}
        output = {"Ok": {"text": "metadata", "attachments": [image], "messages": [{"message_id": message, "session_id": source["session_id"], "input": {"content": [{"Text": "wrong" if mismatch else "report"}, image]}}]}}
        payload = {"kind": "tool", "name": "send_message", "call_id": "receive-call", "progress": {"kind": "finished", "preview": {"description": "", "resource": None, "changes": None}, "result": {"success": True}}}
        c.execute("INSERT INTO message_parts(id,message_id,position,kind,payload,result_payload,input_payload) VALUES('receiver-tool','receiver',0,'tool',?,?,'{}')", (json.dumps(payload), json.dumps(output)))
        for position, blob in enumerate((b"attachment", b"canonical image")):
            c.execute("INSERT INTO part_images VALUES('receiver-tool',?,?,'image/png')", (position, blob))
        c.execute("UPDATE messages SET delivery_kind='consumed',delivery_by='receiver',delivery_part='receiver-tool' WHERE id=?", (message,))
        c.commit()
        return message, image_part

    def test_moves_nested_receipts_and_removes_only_duplicated_images(self):
        message, image_part = self.received_input()
        self.migrate()
        receipt, = self.connection.execute("SELECT delivery_part FROM messages WHERE id=?", (message,)).fetchone()
        kind, payload = self.connection.execute("SELECT kind,payload FROM message_parts WHERE id=?", (receipt,)).fetchone()
        self.assertEqual((kind, json.loads(payload)), ("received", {"kind": "received", "input_ids": [message]}))
        output, = self.connection.execute("SELECT result_payload FROM message_parts WHERE id='receiver-tool'").fetchone()
        self.assertNotIn("messages", json.loads(output)["Ok"])
        self.assertEqual(self.connection.execute("SELECT data FROM part_images WHERE part_id='receiver-tool'").fetchall(), [(b"attachment",)])
        self.assertEqual(self.connection.execute("SELECT data FROM part_images WHERE part_id=?", (image_part,)).fetchall(), [(b"canonical image",)])

    def test_mismatched_nested_input_rolls_back_every_table(self):
        self.received_input(mismatch=True)
        before = self.connection.execute("SELECT * FROM part_images ORDER BY part_id,position").fetchall()
        with self.assertRaisesRegex(ValueError, "receiver-tool.*mismatch"):
            self.migrate()
        self.assertEqual(self.connection.execute("PRAGMA user_version").fetchone()[0], 13)
        self.assertEqual(self.connection.execute("SELECT * FROM part_images ORDER BY part_id,position").fetchall(), before)

    def test_preserves_private_data_images_and_guards(self):
        before = self.connection.execute("SELECT provider,input_payload,result_payload FROM message_parts").fetchall()
        blobs = self.connection.execute("SELECT * FROM part_images").fetchall()
        backup = self.migrate()
        self.assertEqual(self.connection.execute("PRAGMA user_version").fetchone()[0], 14)
        self.assertEqual(self.connection.execute("SELECT provider,input_payload,result_payload FROM message_parts").fetchall(), before)
        self.assertEqual(self.connection.execute("SELECT * FROM part_images").fetchall(), blobs)
        self.assertIsNone(self.migrate())
        self.assertEqual(self.connection.execute("PRAGMA foreign_key_check").fetchall(), [])
        self.assertEqual(self.connection.execute("PRAGMA integrity_check").fetchone()[0], "ok")
        self.assertIsNone(self.connection.execute("SELECT name FROM sqlite_master WHERE name='agent_requests'").fetchone())
        with contextlib.closing(sqlite3.connect(backup)) as saved:
            self.assertEqual(saved.execute("PRAGMA user_version").fetchone()[0], 13)
        with self.assertRaisesRegex(sqlite3.IntegrityError, "immutable"):
            self.connection.execute("UPDATE message_parts SET payload='{}'")

    def test_preview_leaves_schema_and_payloads_unchanged(self):
        before = self.connection.execute("SELECT * FROM message_parts").fetchall()
        self.assertIsNone(self.migrate(False))
        self.assertEqual(self.connection.execute("PRAGMA user_version").fetchone()[0], 13)
        self.assertEqual(self.connection.execute("SELECT * FROM message_parts").fetchall(), before)
        self.assertEqual(list(self.path.glob("*.before-schema14-*.bak")), [])

    def test_copied_results_and_deleted_sources_need_no_request_metadata(self):
        message, source, result = self.notice()
        self.migrate()
        origin, mode = self.connection.execute("SELECT input_origin,input_mode FROM messages WHERE id=?", (message,)).fetchone()
        self.assertEqual(json.loads(origin), {"kind": "agent_finished", "execution": source, "result": result})
        self.assertEqual(mode, "passive")
        contents = [json.loads(row[0])["text"] for row in self.connection.execute("SELECT payload FROM message_parts WHERE message_id=? ORDER BY position", (message,))]
        self.assertEqual(contents, ['', 'kept text', ''])

    def test_pre_execution_cancellation_keeps_request_identity(self):
        message, source, _ = self.notice(cancelled=True)
        self.migrate()
        origin, = self.connection.execute("SELECT input_origin FROM messages WHERE id=?", (message,)).fetchone()
        self.assertEqual(json.loads(origin), {"kind": "request_cancelled", "request": source})

    def test_result_status_requires_the_exact_rust_enum_shape(self):
        for invalid in ({"kind": "stopped", "detail": "end_turn"}, {"kind": "failed"}, {"kind": "cancelled", "detail": "fake"}):
            with self.assertRaisesRegex(ValueError, "invalid legacy result"):
                migration.result_status(invalid)
        self.assertEqual(migration.result_status({"kind": "stopped", "detail": {"Other": "custom"}})["kind"], "stopped")

    def test_malformed_notice_rolls_back_schema_and_data(self):
        self.notice(malformed=True)
        before = self.connection.execute("SELECT id,payload FROM message_parts").fetchall()
        with self.assertRaisesRegex(ValueError, "unrecognized"):
            self.migrate()
        self.assertEqual(self.connection.execute("PRAGMA user_version").fetchone()[0], 13)
        self.assertEqual(self.connection.execute("SELECT id,payload FROM message_parts").fetchall(), before)
        self.assertIsNotNone(self.connection.execute("SELECT name FROM sqlite_master WHERE name='agent_requests'").fetchone())


if __name__ == '__main__':
    unittest.main()
