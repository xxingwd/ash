-- Fresh schema 45. Historical upgrades own their original DDL.

CREATE TABLE projects(id TEXT PRIMARY KEY,directory TEXT NOT NULL UNIQUE,name TEXT,archived INTEGER NOT NULL DEFAULT 0 CHECK(archived IN(0,1)),sort_order INTEGER NOT NULL DEFAULT 0);

CREATE TABLE preferences(key TEXT PRIMARY KEY,value TEXT NOT NULL);

CREATE TABLE sessions(
 id TEXT PRIMARY KEY,project_id TEXT NOT NULL REFERENCES projects(id),
 parent_id TEXT REFERENCES sessions(id),root_id TEXT NOT NULL REFERENCES sessions(id) DEFERRABLE INITIALLY DEFERRED,
 selected_branch_id TEXT NOT NULL,name TEXT NOT NULL,title TEXT,config TEXT NOT NULL,
 archived INTEGER NOT NULL DEFAULT 0 CHECK(archived IN(0,1)),revision INTEGER NOT NULL DEFAULT 0,origin TEXT,created_at TEXT NOT NULL,updated_at TEXT NOT NULL, dispatch_state TEXT NOT NULL DEFAULT 'idle' CHECK (dispatch_state IN ('idle','paused','queued','resume')),
 FOREIGN KEY(selected_branch_id,id) REFERENCES branches(id,session_id) DEFERRABLE INITIALLY DEFERRED,
 CHECK((parent_id IS NULL AND id=root_id) OR (parent_id IS NOT NULL AND id!=root_id AND id!=parent_id))
);

CREATE INDEX sessions_project ON sessions(project_id,id);

CREATE INDEX sessions_root ON sessions(root_id,id);

CREATE TABLE turns (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    branch_id TEXT NOT NULL,
    created_at TEXT NOT NULL,
    state TEXT NOT NULL CHECK(json_valid(state)),
    state_kind TEXT GENERATED ALWAYS AS (json_extract(state,'$.kind')) VIRTUAL NOT NULL
        CHECK(state_kind IN ('pending','withdrawn','running','finished')),
    execution_kind TEXT GENERATED ALWAYS AS (json_extract(state,'$.execution')) VIRTUAL,
    first_item_id TEXT GENERATED ALWAYS AS (json_extract(state,'$.first_item')) VIRTUAL,
    parent_kind TEXT GENERATED ALWAYS AS (json_extract(state,'$.parent.kind')) VIRTUAL,
    parent_turn_id TEXT GENERATED ALWAYS AS (json_extract(state,'$.parent.turn_id')) VIRTUAL,
    parent_item_id TEXT GENERATED ALWAYS AS (json_extract(state,'$.parent.item_id')) VIRTUAL,
    consumed_through TEXT GENERATED ALWAYS AS (json_extract(state,'$.consumed_through')) VIRTUAL,
    UNIQUE(id,session_id),
    FOREIGN KEY(branch_id,session_id) REFERENCES branches(id,session_id) DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY(session_id) REFERENCES sessions(id) ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY(parent_turn_id,session_id) REFERENCES turns(id,session_id)
        DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY(parent_item_id,parent_turn_id,session_id) REFERENCES items(id,turn_id,session_id)
        DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY(first_item_id,id,session_id) REFERENCES items(id,turn_id,session_id)
        DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY(consumed_through,id,session_id) REFERENCES items(id,turn_id,session_id)
        DEFERRABLE INITIALLY DEFERRED,
    CHECK(parent_turn_id IS NULL OR parent_turn_id<>id),
    CHECK((
        (state_kind IN ('pending','withdrawn') AND first_item_id IS NOT NULL
            AND json_type(state,'$.first_item')='text'
            AND json_type(state,'$.execution') IS NULL
            AND json_type(state,'$.parent') IS NULL
            AND json_type(state,'$.started_at') IS NULL
            AND json_type(state,'$.finished_at') IS NULL
            AND json_type(state,'$.result') IS NULL
            AND json_type(state,'$.usage') IS NULL
            AND json_type(state,'$.consumed_through') IS NULL
            AND (state_kind='pending' OR json_type(state,'$.at')='text'))
        OR (state_kind IN ('running','finished') AND first_item_id IS NULL
            AND json_type(state,'$.first_item') IS NULL
            AND execution_kind IS NOT NULL AND execution_kind IN ('conversation','compaction')
            AND json_type(state,'$.started_at')='text'
            AND json_type(state,'$.usage.input_tokens')='integer'
            AND json_extract(state,'$.usage.input_tokens')>=0
            AND json_type(state,'$.usage.output_tokens')='integer'
            AND json_extract(state,'$.usage.output_tokens')>=0
            AND json_type(state,'$.usage.generation_ms')='integer'
            AND json_extract(state,'$.usage.generation_ms')>=0
            AND ((parent_kind IS NULL AND json_type(state,'$.parent')='null')
                OR (parent_kind='end_of_turn' AND parent_turn_id IS NOT NULL AND parent_item_id IS NULL)
                OR (parent_kind='through_item' AND parent_turn_id IS NOT NULL AND parent_item_id IS NOT NULL))
            AND ((state_kind='running' AND json_type(state,'$.finished_at') IS NULL AND json_type(state,'$.result') IS NULL)
                OR (state_kind='finished' AND json_type(state,'$.finished_at')='text'
                    AND json_extract(state,'$.finished_at')>=json_extract(state,'$.started_at')
                    AND json_type(state,'$.result.kind')='text'
                    AND json_extract(state,'$.result.kind') IN ('yielded','stopped','cancelled','interrupted','truncated','failed'))))
    ) IS TRUE)
);

CREATE INDEX turns_session ON turns(session_id,id);

CREATE INDEX turns_session_order ON turns(session_id);

CREATE INDEX turns_branch_state ON turns(session_id,branch_id,state_kind);

CREATE UNIQUE INDEX turns_running ON turns(session_id) WHERE state_kind='running';

CREATE TABLE items (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    turn_id TEXT NOT NULL,
    position INTEGER NOT NULL CHECK(position>=0),
    body TEXT NOT NULL CHECK(json_valid(body)),
    provider TEXT CHECK(provider IS NULL OR json_valid(provider)),
    kind TEXT GENERATED ALWAYS AS (json_extract(body,'$.kind')) VIRTUAL NOT NULL
        CHECK(kind IN ('message','reasoning','tool','context','context_baseline','summary','response_end','continuation_reset')),
    UNIQUE(turn_id,position),
    UNIQUE(id,turn_id,session_id),
    UNIQUE(id,session_id),
    FOREIGN KEY(turn_id,session_id) REFERENCES turns(id,session_id)
        ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED
);

CREATE TABLE item_images (
    item_id TEXT NOT NULL REFERENCES items(id) ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED,
    content_index INTEGER NOT NULL CHECK(content_index>=0),
    data BLOB NOT NULL CHECK(typeof(data)='blob' AND length(data)>0),
    PRIMARY KEY(item_id,content_index)
);

CREATE TABLE goals (
    session_id TEXT PRIMARY KEY REFERENCES sessions(id) DEFERRABLE INITIALLY DEFERRED,
    revision INTEGER NOT NULL CHECK(revision>0),
    goal TEXT CHECK(goal IS NULL OR json_valid(goal)),
    updated_by TEXT CHECK(updated_by IS NULL OR json_valid(updated_by))
);

CREATE TRIGGER items_identity BEFORE INSERT ON items WHEN EXISTS(
    SELECT 1 FROM items WHERE id=NEW.id OR (turn_id=NEW.turn_id AND position=NEW.position)
) BEGIN
    SELECT RAISE(ABORT,'confirmed item identity or position cannot be replaced');
END;

CREATE TRIGGER items_retain BEFORE DELETE ON items WHEN EXISTS(SELECT 1 FROM sessions WHERE id=OLD.session_id) BEGIN
    SELECT RAISE(ABORT,'confirmed item content cannot be removed');
END;

CREATE TRIGGER items_immutable BEFORE UPDATE ON items BEGIN
    SELECT CASE WHEN NEW.id IS NOT OLD.id OR NEW.session_id IS NOT OLD.session_id
        OR NEW.body IS NOT OLD.body OR NEW.provider IS NOT OLD.provider
        THEN RAISE(ABORT,'confirmed item content is immutable') END;
    SELECT CASE WHEN NEW.turn_id IS NOT OLD.turn_id OR NEW.position IS NOT OLD.position THEN
        CASE WHEN (
            OLD.kind='message' AND json_type(OLD.body,'$.submission')='object'
            AND json_extract(OLD.body,'$.source.kind')<>'assistant'
            AND OLD.position=0 AND OLD.turn_id<>NEW.turn_id
            AND EXISTS(SELECT 1 FROM turns source JOIN turns target
                ON source.session_id=target.session_id AND source.branch_id=target.branch_id
                WHERE source.id=OLD.turn_id AND source.session_id=OLD.session_id
                    AND source.state_kind='pending' AND source.first_item_id=OLD.id
                    AND source.branch_id=json_extract(OLD.body,'$.submission.original_branch_id')
                    AND target.id=NEW.turn_id AND target.state_kind='running')
        ) IS NOT TRUE THEN RAISE(ABORT,'only an unconsumed pending input may move') END
    END;
END;

CREATE TRIGGER item_images_identity BEFORE INSERT ON item_images WHEN EXISTS(
    SELECT 1 FROM item_images WHERE item_id=NEW.item_id AND content_index=NEW.content_index
) BEGIN
    SELECT RAISE(ABORT,'confirmed image content cannot be replaced');
END;

CREATE TRIGGER item_images_immutable BEFORE UPDATE ON item_images BEGIN
    SELECT RAISE(ABORT,'confirmed image content is immutable');
END;

CREATE TRIGGER item_images_retain BEFORE DELETE ON item_images WHEN EXISTS(SELECT 1 FROM items WHERE id=OLD.item_id) BEGIN
    SELECT RAISE(ABORT,'confirmed image content cannot be removed');
END;

CREATE TABLE branches (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED,
    fork TEXT CHECK(fork IS NULL OR json_valid(fork)),
    head TEXT CHECK(head IS NULL OR json_valid(head)),
    request TEXT NOT NULL CHECK(json_valid(request)),
    provider_floor TEXT CHECK(provider_floor IS NULL OR json_valid(provider_floor)),
    next_queue INTEGER NOT NULL CHECK(next_queue>0),
    rowid_ordered INTEGER NOT NULL DEFAULT 0 CHECK(rowid_ordered IN (0,1)),
    head_kind TEXT GENERATED ALWAYS AS (json_extract(head,'$.kind')) VIRTUAL,
    head_turn_id TEXT GENERATED ALWAYS AS (CASE WHEN head_kind='running' THEN json_extract(head,'$.turn_id') ELSE json_extract(head,'$.cursor.turn_id') END) VIRTUAL,
    head_item_id TEXT GENERATED ALWAYS AS (json_extract(head,'$.cursor.item_id')) VIRTUAL,
    fork_turn_id TEXT GENERATED ALWAYS AS (json_extract(fork,'$.turn_id')) VIRTUAL,
    fork_item_id TEXT GENERATED ALWAYS AS (json_extract(fork,'$.item_id')) VIRTUAL,
    provider_turn_id TEXT GENERATED ALWAYS AS (json_extract(provider_floor,'$.turn_id')) VIRTUAL,
    provider_item_id TEXT GENERATED ALWAYS AS (json_extract(provider_floor,'$.item_id')) VIRTUAL,
    UNIQUE(id,session_id),
    FOREIGN KEY(head_turn_id,session_id) REFERENCES turns(id,session_id) DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY(head_item_id,head_turn_id,session_id) REFERENCES items(id,turn_id,session_id) DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY(fork_turn_id,session_id) REFERENCES turns(id,session_id) DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY(fork_item_id,fork_turn_id,session_id) REFERENCES items(id,turn_id,session_id) DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY(provider_turn_id,session_id) REFERENCES turns(id,session_id) DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY(provider_item_id,provider_turn_id,session_id) REFERENCES items(id,turn_id,session_id) DEFERRABLE INITIALLY DEFERRED,
    CHECK((head IS NULL OR (head_turn_id IS NOT NULL AND (
        (head_kind='running' AND head_item_id IS NULL)
        OR (head_kind='fixed' AND ((json_extract(head,'$.cursor.kind')='end_of_turn' AND head_item_id IS NULL)
            OR (json_extract(head,'$.cursor.kind')='through_item' AND head_item_id IS NOT NULL)))
    ))) IS TRUE),
    CHECK((fork IS NULL OR (fork_turn_id IS NOT NULL AND (
        (json_extract(fork,'$.kind')='end_of_turn' AND fork_item_id IS NULL)
        OR (json_extract(fork,'$.kind')='through_item' AND fork_item_id IS NOT NULL)
    ))) IS TRUE),
    CHECK((provider_floor IS NULL OR (provider_turn_id IS NOT NULL AND (
        (json_extract(provider_floor,'$.kind')='through_turn' AND provider_item_id IS NULL)
        OR (json_extract(provider_floor,'$.kind')='through_item' AND provider_item_id IS NOT NULL)
    ))) IS TRUE)
);

CREATE INDEX branches_session ON branches(session_id,id);

CREATE TABLE host_operations (
    owner_session TEXT NOT NULL REFERENCES sessions(id) DEFERRABLE INITIALLY DEFERRED,
    operation_id TEXT NOT NULL,
    request TEXT NOT NULL CHECK(json_valid(request)),
    receipt TEXT NOT NULL CHECK(json_valid(receipt)),
    PRIMARY KEY(owner_session,operation_id)
);

CREATE TABLE session_workspaces(
 session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
 project_id TEXT NOT NULL REFERENCES projects(id)
);

CREATE TABLE agent_creations (
    session_id TEXT PRIMARY KEY REFERENCES sessions(id) DEFERRABLE INITIALLY DEFERRED,
    source_session TEXT NOT NULL REFERENCES sessions(id) DEFERRABLE INITIALLY DEFERRED,
    source TEXT NOT NULL CHECK(json_valid(source)),
    input_id TEXT NOT NULL,
    request TEXT NOT NULL CHECK(json_valid(request)),
    source_kind TEXT GENERATED ALWAYS AS (json_extract(source,'$.kind')) VIRTUAL NOT NULL
        CHECK(source_kind IN ('tool','host')),
    tool_turn_id TEXT GENERATED ALWAYS AS (json_extract(source,'$.invocation.turn_id')) VIRTUAL,
    tool_item_id TEXT GENERATED ALWAYS AS (json_extract(source,'$.invocation.tool_item_id')) VIRTUAL,
    operation_id TEXT GENERATED ALWAYS AS (json_extract(source,'$.operation_id')) VIRTUAL,
    host_source_item_id TEXT GENERATED ALWAYS AS (json_extract(source,'$.source.item_id')) VIRTUAL,
    UNIQUE(source_session,tool_item_id),
    UNIQUE(source_session,operation_id),
    FOREIGN KEY(input_id,session_id) REFERENCES items(id,session_id) DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY(tool_turn_id,source_session) REFERENCES turns(id,session_id) DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY(source_session,operation_id) REFERENCES host_operations(owner_session,operation_id) DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY(host_source_item_id,source_session) REFERENCES items(id,session_id) DEFERRABLE INITIALLY DEFERRED,
    CHECK((
        (source_kind='tool' AND operation_id IS NULL AND host_source_item_id IS NULL
            AND json_type(source,'$.invocation.session_id')='text'
            AND json_extract(source,'$.invocation.session_id')=source_session
            AND json_type(source,'$.invocation.turn_id')='text'
            AND json_type(source,'$.invocation.tool_item_id')='text'
            AND tool_turn_id IS NOT NULL AND tool_item_id IS NOT NULL)
        OR (source_kind='host' AND tool_turn_id IS NULL AND tool_item_id IS NULL
            AND json_type(source,'$.operation_id')='text' AND operation_id IS NOT NULL
            AND json_type(source,'$.source.session_id')='text'
            AND json_extract(source,'$.source.session_id')=source_session
            AND json_type(source,'$.source.item_id')='text' AND host_source_item_id IS NOT NULL
            AND json_type(source,'$.source.content_index')='null')
    ) IS TRUE)
);

CREATE TRIGGER agent_creation_identity BEFORE INSERT ON agent_creations WHEN EXISTS(
    SELECT 1 FROM agent_creations WHERE session_id=NEW.session_id
        OR (source_session=NEW.source_session AND tool_item_id=NEW.tool_item_id)
        OR (source_session=NEW.source_session AND operation_id=NEW.operation_id)
) BEGIN
    SELECT RAISE(ABORT,'creation identity cannot be replaced');
END;

CREATE TRIGGER agent_creation_immutable BEFORE UPDATE ON agent_creations BEGIN
    SELECT RAISE(ABORT,'creation identity and request are immutable');
END;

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

CREATE TABLE bot_threads (
    session_id TEXT PRIMARY KEY REFERENCES bots(session_id) ON DELETE CASCADE,
    owner_id TEXT NOT NULL REFERENCES bots(session_id) ON DELETE RESTRICT,
    CHECK(session_id <> owner_id)
);

CREATE INDEX bot_threads_by_owner ON bot_threads(owner_id);

CREATE TABLE bot_channel_accounts (
    account_id TEXT PRIMARY KEY,
    bot_id TEXT NOT NULL REFERENCES bots(session_id) ON DELETE CASCADE,
    transport TEXT NOT NULL CHECK(json_valid(transport))
);

CREATE TABLE bot_account_threads (
    session_id TEXT PRIMARY KEY REFERENCES bot_threads(session_id) ON DELETE CASCADE,
    account_id TEXT NOT NULL,
    conversation TEXT NOT NULL
);

CREATE INDEX bot_account_threads_route ON bot_account_threads(account_id,conversation);

CREATE VIEW bot_private_channel_inputs AS
SELECT i.input_id, c.bot_id AS session_id, t.owner_id
FROM channel_inputs i
JOIN channels c ON c.id=i.channel_id AND c.enabled=1
JOIN bot_account_threads r ON r.session_id=c.bot_id AND r.conversation=i.conversation
JOIN bot_threads t ON t.session_id=r.session_id
JOIN bot_channel_accounts a ON a.account_id=r.account_id AND a.bot_id=t.owner_id
WHERE i.sender<>'' AND (
      (substr(a.account_id,1,3)='qq:' AND r.conversation='c2c:' || i.sender)
   OR (substr(a.account_id,1,7)='feishu:' AND r.conversation='p2p:' || i.sender)
   OR (substr(a.account_id,1,7)='weixin:' AND r.conversation=i.sender)
);

CREATE TABLE session_starts (
    session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    project_id TEXT NOT NULL,
    model TEXT NOT NULL,
    branch_id TEXT NOT NULL,
    input_item_id TEXT NOT NULL,
    input_hash TEXT NOT NULL
);

CREATE TRIGGER session_starts_immutable BEFORE UPDATE ON session_starts BEGIN
    SELECT RAISE(ABORT,'session start receipt is immutable');
END;

CREATE TABLE bot_schedules (
    id TEXT PRIMARY KEY NOT NULL,
    bot_id TEXT NOT NULL REFERENCES bots(session_id) ON DELETE CASCADE,
    config TEXT NOT NULL,
    next_at INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    last_run TEXT,
    running_at INTEGER
);

CREATE INDEX bot_schedules_bot_id ON bot_schedules(bot_id);

CREATE INDEX bot_schedules_next_at ON bot_schedules(next_at);

CREATE TABLE session_tombstones (session_id TEXT PRIMARY KEY);

CREATE TRIGGER sessions_tombstone AFTER DELETE ON sessions BEGIN
    INSERT OR IGNORE INTO session_tombstones(session_id) VALUES(OLD.id);
END;

CREATE TRIGGER sessions_no_reuse BEFORE INSERT ON sessions WHEN EXISTS (SELECT 1 FROM session_tombstones WHERE session_id=NEW.id) BEGIN
    SELECT RAISE(ABORT,'session id has been deleted');
END;

CREATE TRIGGER sessions_id_immutable BEFORE UPDATE OF id ON sessions WHEN NEW.id != OLD.id BEGIN
    SELECT RAISE(ABORT,'session id is immutable');
END;
