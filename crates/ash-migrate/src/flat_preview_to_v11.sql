-- Imported acceptance is historical, never a live host operation or dispatch grant.
CREATE TABLE imported_host_operations (
    owner_session TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    operation_id TEXT NOT NULL,
    request TEXT NOT NULL CHECK (json_valid(request)),
    receipt TEXT NOT NULL CHECK (json_valid(receipt)),
    PRIMARY KEY (owner_session, operation_id)
) STRICT;

CREATE TABLE imported_agent_creations (
    child_id TEXT PRIMARY KEY NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    parent_id TEXT NOT NULL REFERENCES sessions(id),
    input_item_id TEXT NOT NULL UNIQUE,
    child_branch_id TEXT NOT NULL,
    source TEXT NOT NULL CHECK (json_valid(source)),
    request TEXT NOT NULL CHECK (json_valid(request)),
    CHECK (child_id <> parent_id),
    FOREIGN KEY (input_item_id, child_branch_id, child_id) REFERENCES items(id, branch_id, session_id)
) STRICT;
