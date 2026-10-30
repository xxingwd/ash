CREATE TABLE branches (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    fork_message_id TEXT,
    head_message_id TEXT,
    request TEXT NOT NULL,
    provider_floor INTEGER NOT NULL DEFAULT -1,
    next_queue INTEGER NOT NULL DEFAULT 1 CHECK(next_queue>0),
    UNIQUE(id,session_id),
    FOREIGN KEY(fork_message_id,session_id) REFERENCES messages(id,session_id)
        DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY(head_message_id,session_id) REFERENCES messages(id,session_id)
        DEFERRABLE INITIALLY DEFERRED
);
CREATE INDEX branches_session ON branches(session_id,id);
CREATE INDEX branches_fork ON branches(fork_message_id,session_id);
CREATE INDEX branches_head ON branches(head_message_id,session_id);
CREATE TABLE messages (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    branch_id TEXT NOT NULL,
    parent_id TEXT,
    depth INTEGER CHECK(depth>=0),
    role TEXT NOT NULL CHECK(role IN ('user','assistant','system')),
    kind TEXT NOT NULL CHECK(kind IN ('normal','compaction')),
    reply_to TEXT,
    source TEXT,
    queue_order INTEGER CHECK(queue_order>0),
    delivery_kind TEXT CHECK(delivery_kind IN ('queued','claimed','consumed','withdrawn')),
    delivery_by TEXT,
    delivery_part TEXT,
    delivery_at TEXT,
    execution_kind TEXT CHECK(execution_kind IN ('running','finished')),
    started_at TEXT,
    finished_at TEXT,
    result TEXT,
    input_tokens INTEGER NOT NULL DEFAULT 0 CHECK(input_tokens>=0),
    output_tokens INTEGER NOT NULL DEFAULT 0 CHECK(output_tokens>=0),
    generation_ms INTEGER NOT NULL DEFAULT 0 CHECK(generation_ms>=0),
    created_at TEXT NOT NULL,
    UNIQUE(id,session_id),
    UNIQUE(branch_id,queue_order),
    FOREIGN KEY(branch_id,session_id) REFERENCES branches(id,session_id),
    FOREIGN KEY(parent_id,session_id) REFERENCES messages(id,session_id),
    FOREIGN KEY(delivery_by,session_id) REFERENCES messages(id,session_id)
        DEFERRABLE INITIALLY DEFERRED,
    CHECK(parent_id IS NULL OR parent_id!=id),
    CHECK((depth IS NULL AND parent_id IS NULL) OR depth IS NOT NULL),
    CHECK((role='user' AND kind='normal' AND queue_order IS NOT NULL
            AND delivery_kind IS NOT NULL AND execution_kind IS NULL)
        OR (role='assistant' AND queue_order IS NULL AND delivery_kind IS NULL
            AND execution_kind IS NOT NULL AND depth IS NOT NULL)
        OR (role='system' AND kind='compaction' AND queue_order IS NULL
            AND delivery_kind IS NULL AND execution_kind IS NOT NULL AND depth IS NOT NULL)),
    CHECK((delivery_kind IS NULL AND delivery_by IS NULL AND delivery_part IS NULL AND delivery_at IS NULL)
        OR (delivery_kind IS 'queued' AND depth IS NULL AND delivery_by IS NULL AND delivery_part IS NULL AND delivery_at IS NULL)
        OR (delivery_kind IS 'claimed' AND depth IS NOT NULL AND delivery_by IS NOT NULL AND delivery_part IS NULL AND delivery_at IS NULL)
        OR (delivery_kind IS 'consumed' AND depth IS NULL AND source IS NOT NULL AND delivery_by IS NOT NULL AND delivery_part IS NOT NULL AND delivery_at IS NULL)
        OR (delivery_kind IS 'withdrawn' AND depth IS NULL AND delivery_by IS NULL AND delivery_part IS NULL AND delivery_at IS NOT NULL)),
    CHECK((execution_kind IS NULL AND started_at IS NULL AND finished_at IS NULL AND result IS NULL
            AND input_tokens=0 AND output_tokens=0 AND generation_ms=0)
        OR (execution_kind IS 'running' AND started_at IS NOT NULL AND finished_at IS NULL AND result IS NULL)
        OR (execution_kind IS 'finished' AND started_at IS NOT NULL AND finished_at IS NOT NULL AND finished_at>=started_at AND result IS NOT NULL))
);
CREATE INDEX messages_children ON messages(session_id,parent_id,id);
CREATE INDEX messages_delivery_by ON messages(delivery_by,session_id);
CREATE INDEX messages_queue ON messages(branch_id,queue_order) WHERE delivery_kind='queued';
CREATE UNIQUE INDEX messages_active ON messages(session_id) WHERE execution_kind='running';
CREATE INDEX messages_source ON messages(json_extract(source,'$.message_id'),branch_id,queue_order)
    WHERE source IS NOT NULL;
CREATE TABLE message_parts (
    id TEXT PRIMARY KEY,
    message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    position INTEGER NOT NULL CHECK(position>=0),
    kind TEXT NOT NULL CHECK(kind IN ('text','image','reasoning','tool','summary','context','context_baseline')),
    payload TEXT NOT NULL,
    provider TEXT,
    covered_through TEXT REFERENCES messages(id),
    UNIQUE(message_id,position),
    CHECK(covered_through IS NULL OR kind='summary')
);
CREATE INDEX message_summaries ON message_parts(message_id,position) WHERE covered_through IS NOT NULL;
CREATE INDEX message_coverage ON message_parts(covered_through);
CREATE TABLE part_images (
    part_id TEXT NOT NULL REFERENCES message_parts(id) ON DELETE CASCADE,
    position INTEGER NOT NULL CHECK(position>=0),
    data BLOB NOT NULL,
    PRIMARY KEY(part_id,position)
);
CREATE TRIGGER part_image_insert BEFORE INSERT ON part_images BEGIN
    SELECT CASE WHEN NOT EXISTS(
        SELECT 1 FROM message_parts p JOIN messages m ON m.id=p.message_id
        WHERE p.id=NEW.part_id AND
            (m.execution_kind IS 'running' OR (m.role='user' AND m.delivery_kind IS 'queued'))
    ) THEN RAISE(ABORT,'message does not accept images') END;
END;
CREATE TRIGGER part_image_update BEFORE UPDATE ON part_images BEGIN
    SELECT RAISE(ABORT,'confirmed images are immutable');
END;
CREATE TRIGGER message_parent_insert BEFORE INSERT ON messages WHEN NEW.depth IS NOT NULL BEGIN
    SELECT CASE WHEN NOT (
        (NEW.parent_id IS NULL AND NEW.depth=0)
        OR EXISTS(SELECT 1 FROM messages p WHERE p.id=NEW.parent_id
            AND p.session_id=NEW.session_id AND p.depth=NEW.depth-1)
    ) THEN RAISE(ABORT,'invalid message parent') END;
END;
CREATE TRIGGER message_parent_update BEFORE UPDATE OF parent_id,depth ON messages BEGIN
    SELECT CASE WHEN (OLD.depth IS NOT NULL AND
        (NEW.parent_id IS NOT OLD.parent_id OR NEW.depth IS NOT OLD.depth))
        OR (NEW.depth IS NOT NULL AND NOT (
            (NEW.parent_id IS NULL AND NEW.depth=0)
            OR EXISTS(SELECT 1 FROM messages p WHERE p.id=NEW.parent_id
                AND p.session_id=NEW.session_id AND p.depth=NEW.depth-1)
        )) THEN RAISE(ABORT,'immutable or invalid message parent') END;
END;
CREATE TRIGGER message_identity_update BEFORE UPDATE ON messages BEGIN
    SELECT CASE WHEN NEW.id!=OLD.id OR NEW.session_id!=OLD.session_id OR NEW.branch_id!=OLD.branch_id
        OR NEW.role!=OLD.role OR NEW.kind!=OLD.kind OR NEW.created_at!=OLD.created_at
        OR NEW.queue_order IS NOT OLD.queue_order OR NEW.reply_to IS NOT OLD.reply_to OR NEW.source IS NOT OLD.source
        OR OLD.execution_kind IS 'finished'
        OR NEW.input_tokens<OLD.input_tokens OR NEW.output_tokens<OLD.output_tokens OR NEW.generation_ms<OLD.generation_ms
        THEN RAISE(ABORT,'immutable message or decreasing usage') END;
END;
CREATE TRIGGER message_part_insert BEFORE INSERT ON message_parts BEGIN
    SELECT CASE WHEN NOT EXISTS(SELECT 1 FROM messages m WHERE m.id=NEW.message_id
        AND (m.execution_kind IS 'running' OR (m.role='user' AND m.delivery_kind IS 'queued')))
        THEN RAISE(ABORT,'message does not accept parts') END;
END;
CREATE TRIGGER message_part_update BEFORE UPDATE ON message_parts BEGIN
    SELECT RAISE(ABORT,'confirmed parts are immutable');
END;

-- Routing and completion metadata only. Inputs and results remain ordinary Messages.
CREATE TABLE agent_requests (
    input_id TEXT PRIMARY KEY,
    source_session TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    target_session TEXT NOT NULL,
    mode TEXT NOT NULL CHECK(mode IN ('none','sync','async')),
    source TEXT NOT NULL,
    notification_id TEXT NOT NULL UNIQUE,
    result TEXT,
    execution_id TEXT
);
CREATE INDEX agent_requests_target ON agent_requests(target_session) WHERE result IS NULL;
CREATE INDEX agent_requests_source ON agent_requests(source_session,input_id);
CREATE TABLE agent_creations (
    session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    source_session TEXT NOT NULL,
    source_part TEXT NOT NULL,
    input_id TEXT,
    request TEXT NOT NULL,
    UNIQUE(source_session,source_part)
);
CREATE TABLE message_file_changes (
    message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    position INTEGER NOT NULL CHECK(position>=0),
    path TEXT NOT NULL,
    previous_path TEXT,
    status TEXT NOT NULL CHECK(status IN ('added','deleted','modified')),
    stats TEXT NOT NULL CHECK(json_valid(stats)),
    patch TEXT,
    PRIMARY KEY(message_id, position)
);
CREATE TRIGGER message_file_change_insert BEFORE INSERT ON message_file_changes BEGIN
    SELECT CASE WHEN NOT EXISTS(
        SELECT 1 FROM messages m WHERE m.id=NEW.message_id
            AND m.role='assistant' AND m.execution_kind='running'
    ) THEN RAISE(ABORT,'message does not accept file changes') END;
END;
CREATE TRIGGER message_file_change_update BEFORE UPDATE ON message_file_changes BEGIN
    SELECT RAISE(ABORT,'file changes are immutable');
END;
