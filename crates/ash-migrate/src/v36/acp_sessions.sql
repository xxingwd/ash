CREATE TABLE acp_sessions (
    session_id TEXT NOT NULL PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    external_id TEXT NOT NULL,
    pending_turn_id TEXT,
    model TEXT
);
