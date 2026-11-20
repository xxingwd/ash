CREATE TABLE bots(
    session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    enabled INTEGER NOT NULL CHECK(enabled IN(0,1)),
    creation_spec TEXT NOT NULL CHECK(json_valid(creation_spec)),
    model_override TEXT
);
CREATE TABLE bot_workspaces(
    project_id TEXT PRIMARY KEY REFERENCES projects(id),
    bot_id TEXT UNIQUE REFERENCES bots(session_id) ON DELETE SET NULL
);
CREATE TABLE bot_allowed_projects(
    bot_id TEXT NOT NULL REFERENCES bots(session_id) ON DELETE CASCADE,
    project_id TEXT NOT NULL REFERENCES projects(id),
    PRIMARY KEY(bot_id,project_id)
);
CREATE TABLE channels(
    id TEXT PRIMARY KEY,
    bot_id TEXT NOT NULL UNIQUE REFERENCES bots(session_id) ON DELETE CASCADE,
    config TEXT NOT NULL CHECK(json_valid(config)),
    enabled INTEGER NOT NULL CHECK(enabled IN(0,1))
);
CREATE TABLE channel_inputs(
    input_id TEXT PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
    channel_id TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    external_id TEXT NOT NULL,
    sender TEXT NOT NULL,
    conversation TEXT NOT NULL,
    reply_context TEXT,
    UNIQUE(channel_id,external_id)
);
CREATE INDEX channel_inputs_channel ON channel_inputs(channel_id,input_id);
CREATE TABLE bot_tasks(
    task_input_id TEXT PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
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
CREATE TABLE channel_credentials(
    account_id TEXT PRIMARY KEY,
    secret TEXT NOT NULL,
    version TEXT NOT NULL
);
