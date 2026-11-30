CREATE TABLE acp_branches (
    branch_id TEXT NOT NULL PRIMARY KEY REFERENCES branches(id) ON DELETE CASCADE,
    external_id TEXT NOT NULL,
    pending_turn_id TEXT,
    model TEXT,
    fork_supported INTEGER NOT NULL DEFAULT 0 CHECK (fork_supported IN (0,1))
);
