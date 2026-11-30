CREATE TABLE acp_branch_options (
    branch_id TEXT NOT NULL REFERENCES acp_branches(branch_id) ON DELETE CASCADE,
    config_id TEXT NOT NULL,
    value TEXT NOT NULL CHECK (json_valid(value) AND json_type(value) IN ('text','true','false')),
    PRIMARY KEY(branch_id, config_id)
);
