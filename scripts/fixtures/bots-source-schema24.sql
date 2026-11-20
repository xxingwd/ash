-- Frozen schema 24 identities for Bot policy conversion; not the current runtime schema.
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

CREATE TABLE session_workspaces(
    session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    project_id TEXT NOT NULL REFERENCES projects(id)
);

CREATE TABLE bots(
    session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    enabled INTEGER NOT NULL CHECK(enabled IN(0,1)),
    creation_spec TEXT NOT NULL CHECK(json_valid(creation_spec)),
    model_override TEXT
);
CREATE TABLE channels(
    id TEXT PRIMARY KEY,
    bot_id TEXT NOT NULL UNIQUE REFERENCES bots(session_id) ON DELETE CASCADE,
    config TEXT NOT NULL CHECK(json_valid(config)),
    enabled INTEGER NOT NULL CHECK(enabled IN(0,1))
);
CREATE TABLE channel_inputs(
    input_id TEXT PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
    channel_id TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    external_id TEXT NOT NULL,
    sender TEXT NOT NULL,
    conversation TEXT NOT NULL,
    reply_context TEXT,
    UNIQUE(channel_id,external_id)
);
CREATE INDEX channel_inputs_channel ON channel_inputs(channel_id,input_id);
CREATE TABLE bot_tasks(
    task_input_id TEXT PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
    channel_input_id TEXT NOT NULL REFERENCES channel_inputs(input_id) ON DELETE CASCADE
);
CREATE INDEX bot_tasks_origin ON bot_tasks(channel_input_id,task_input_id);
CREATE TABLE channel_deliveries(
    id TEXT PRIMARY KEY,
    channel_id TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    input_id TEXT NOT NULL REFERENCES channel_inputs(input_id) ON DELETE CASCADE,
    external_id TEXT NOT NULL,
    conversation TEXT NOT NULL,
    reply_context TEXT,
    sequence INTEGER NOT NULL CHECK(sequence>0),
    text TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN('pending','sending','sent','failed','unknown')),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK(attempts>=0),
    receipt TEXT,
    error TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    CHECK((state IN('pending','sending') AND receipt IS NULL AND error IS NULL)
        OR (state='sent' AND error IS NULL)
        OR state IN('failed','unknown')),
    UNIQUE(input_id,sequence)
);
CREATE INDEX channel_deliveries_channel ON channel_deliveries(channel_id,state,id);
CREATE INDEX channel_deliveries_input ON channel_deliveries(input_id,id);
CREATE INDEX channel_deliveries_pending ON channel_deliveries(state,id) WHERE state='pending';
CREATE TABLE channel_cursors(
    account_id TEXT PRIMARY KEY,
    cursor TEXT NOT NULL
);
