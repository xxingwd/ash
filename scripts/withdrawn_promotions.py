"""Offline correction for followups withdrawn without clearing their promotion."""

PENDING_REPAIR = """
    role='user' AND input_mode='followup' AND delivery_kind='withdrawn'
    AND steer_by IS NOT NULL
"""


def count(connection):
    return connection.execute(
        f"SELECT count(*) FROM messages WHERE {PENDING_REPAIR}"
    ).fetchone()[0]


def apply(connection):
    connection.execute(f"UPDATE messages SET steer_by=NULL WHERE {PENDING_REPAIR}")
