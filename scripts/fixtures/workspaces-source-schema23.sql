-- Frozen schema 23 tables whose identities and constraints workspace migration relies on.
CREATE TABLE projects(id TEXT PRIMARY KEY,directory TEXT NOT NULL UNIQUE,name TEXT,archived INTEGER NOT NULL DEFAULT 0 CHECK(archived IN(0,1)),sort_order INTEGER NOT NULL DEFAULT 0);
CREATE TABLE sessions(
 id TEXT PRIMARY KEY,project_id TEXT NOT NULL REFERENCES projects(id),
 parent_id TEXT REFERENCES sessions(id),root_id TEXT NOT NULL REFERENCES sessions(id) DEFERRABLE INITIALLY DEFERRED,
 selected_branch_id TEXT NOT NULL,name TEXT NOT NULL,title TEXT,config TEXT NOT NULL,
 archived INTEGER NOT NULL DEFAULT 0 CHECK(archived IN(0,1)),revision INTEGER NOT NULL DEFAULT 0,origin TEXT,created_at TEXT NOT NULL,updated_at TEXT NOT NULL,
 FOREIGN KEY(selected_branch_id,id) REFERENCES branches(id,session_id) DEFERRABLE INITIALLY DEFERRED,
 CHECK((parent_id IS NULL AND id=root_id) OR (parent_id IS NOT NULL AND id!=root_id AND id!=parent_id))
);
CREATE INDEX sessions_project ON sessions(project_id,id);
CREATE INDEX sessions_root ON sessions(root_id,id);

CREATE TABLE agent_creations (
    session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    source_session TEXT NOT NULL,
    source_part TEXT,
    input_id TEXT,
    request TEXT NOT NULL,
    source_operation TEXT,
    CHECK((source_part IS NOT NULL AND source_operation IS NULL)
        OR (source_part IS NULL AND source_operation IS NOT NULL)),
    UNIQUE(source_session,source_part),
    UNIQUE(source_session,source_operation)
);
CREATE TABLE host_operations(
    owner_session TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    operation_id TEXT NOT NULL,
    request TEXT NOT NULL CHECK(json_valid(request)),
    receipt TEXT NOT NULL CHECK(json_valid(receipt)),
    PRIMARY KEY(owner_session,operation_id)
);
