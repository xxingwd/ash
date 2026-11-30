CREATE TABLE acp_fork_points (
    turn_id TEXT NOT NULL PRIMARY KEY REFERENCES turns(id) ON DELETE CASCADE,
    cursor_id TEXT NOT NULL
);
