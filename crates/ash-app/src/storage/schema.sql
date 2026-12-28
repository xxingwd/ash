CREATE TABLE projects (
    id TEXT PRIMARY KEY NOT NULL,
    directory TEXT NOT NULL UNIQUE,
    name TEXT,
    sort_order INTEGER NOT NULL DEFAULT 0 CHECK (sort_order >= 0),
    archived INTEGER NOT NULL DEFAULT 0 CHECK (archived IN (0,1))
) STRICT;

CREATE TABLE sessions (
    id TEXT PRIMARY KEY NOT NULL,
    project_id TEXT NOT NULL REFERENCES projects(id),
    parent_id TEXT,
    root_id TEXT NOT NULL,
    selected_branch_id TEXT NOT NULL,
    name TEXT NOT NULL,
    title TEXT,
    config TEXT NOT NULL CHECK (json_valid(config)),
    origin TEXT CHECK (origin IS NULL OR json_valid(origin)),
    archived INTEGER NOT NULL DEFAULT 0 CHECK (archived IN (0,1)),
    revision INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL CHECK (updated_at >= created_at),
    usage TEXT NOT NULL CHECK (json_valid(usage)),
    dispatch_state TEXT NOT NULL DEFAULT 'idle' CHECK (dispatch_state IN ('idle','queued','resume','paused')),
    execution_id TEXT UNIQUE,
    execution_branch_id TEXT,
    started_at TEXT,
    consumed_through INTEGER CHECK (consumed_through > 0),
    last_result TEXT,
    CHECK ((parent_id IS NULL AND root_id = id) OR (parent_id IS NOT NULL AND parent_id = root_id AND root_id <> id)),
    CHECK ((execution_id IS NULL) = (execution_branch_id IS NULL)),
    CHECK ((execution_id IS NULL) = (started_at IS NULL)),
    CHECK (execution_branch_id IS NULL OR execution_branch_id = selected_branch_id),
    UNIQUE (id, project_id),
    UNIQUE (id, root_id, project_id),
    FOREIGN KEY (root_id, project_id) REFERENCES sessions(id, project_id),
    FOREIGN KEY (parent_id, root_id, project_id) REFERENCES sessions(id, root_id, project_id),
    FOREIGN KEY (selected_branch_id, id) REFERENCES branches(id, session_id) DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY (execution_branch_id, id) REFERENCES branches(id, session_id)
) STRICT;

CREATE INDEX sessions_project ON sessions(project_id, id);

CREATE INDEX sessions_root ON sessions(root_id, id);

CREATE TABLE session_tombstones (session_id TEXT PRIMARY KEY NOT NULL) STRICT;

CREATE TRIGGER sessions_tombstone AFTER DELETE ON sessions BEGIN
    INSERT INTO session_tombstones(session_id) VALUES(OLD.id);
END;

CREATE TRIGGER sessions_no_reuse BEFORE INSERT ON sessions
WHEN EXISTS (SELECT 1 FROM session_tombstones WHERE session_id=NEW.id) BEGIN
    SELECT RAISE(ABORT,'session id has been deleted');
END;

CREATE TRIGGER sessions_id_immutable BEFORE UPDATE OF id ON sessions WHEN OLD.id<>NEW.id BEGIN
    SELECT RAISE(ABORT,'session id is immutable');
END;

CREATE TABLE session_child_models (
    session_id TEXT PRIMARY KEY NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    model TEXT NOT NULL CHECK (length(model)>0)
) STRICT;

CREATE TABLE plugin_scopes (
    id INTEGER PRIMARY KEY,
    plugin TEXT NOT NULL,
    session_id TEXT REFERENCES sessions(id) ON DELETE CASCADE,
    shared INTEGER NOT NULL CHECK (shared IN (0,1) AND (session_id IS NOT NULL OR shared=0)),
    revision INTEGER NOT NULL CHECK (revision > 0),
    UNIQUE(plugin, session_id, shared)
) STRICT;

CREATE UNIQUE INDEX plugin_global ON plugin_scopes(plugin) WHERE session_id IS NULL;

CREATE TABLE plugin_state (
    scope INTEGER NOT NULL REFERENCES plugin_scopes(id) ON DELETE CASCADE,
    key TEXT NOT NULL CHECK (length(key)>0),
    body TEXT NOT NULL CHECK (json_valid(body)),
    PRIMARY KEY(scope, key)
) STRICT;

CREATE TABLE plugin_idle (
    session_id TEXT PRIMARY KEY NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    execution_id TEXT NOT NULL UNIQUE,
    reason TEXT NOT NULL CHECK (json_valid(reason)),
    attempt INTEGER NOT NULL CHECK (attempt BETWEEN 0 AND 255)
) STRICT;

CREATE TRIGGER discard_idle AFTER UPDATE OF execution_id, selected_branch_id, dispatch_state, archived ON sessions
WHEN NEW.execution_id IS NOT NULL OR NEW.selected_branch_id<>OLD.selected_branch_id
    OR NEW.dispatch_state='paused' OR NEW.archived
BEGIN
    DELETE FROM plugin_idle WHERE session_id=NEW.id;
END;

CREATE TABLE branches (
    id TEXT PRIMARY KEY NOT NULL,
    session_id TEXT NOT NULL REFERENCES sessions(id),
    head_span_id TEXT,
    head_position INTEGER CHECK (head_position > 0),
    history_head INTEGER CHECK (history_head > 0),
    next_position INTEGER NOT NULL DEFAULT 1 CHECK (next_position > 0),
    next_queue INTEGER NOT NULL DEFAULT 1 CHECK (next_queue > 0),
    resume_through INTEGER NOT NULL DEFAULT 0 CHECK (resume_through >= 0 AND resume_through < next_queue),
    queue_version INTEGER NOT NULL DEFAULT 0 CHECK (queue_version >= 0),
    provider_floor INTEGER CHECK (provider_floor > 0),
    CHECK ((head_span_id IS NULL) = (head_position IS NULL)),
    CHECK (history_head IS NULL OR (head_position IS NOT NULL AND history_head <= head_position)),
    CHECK (head_position IS NULL OR head_position < next_position),
    UNIQUE (id, session_id),
    FOREIGN KEY (head_span_id, session_id) REFERENCES history_spans(id, session_id)
) STRICT;

CREATE TRIGGER discard_idle_on_input AFTER UPDATE OF queue_version ON branches
WHEN NEW.queue_version<>OLD.queue_version
BEGIN
    DELETE FROM plugin_idle WHERE session_id=NEW.session_id;
END;

CREATE TABLE history_spans (
    id TEXT PRIMARY KEY NOT NULL,
    session_id TEXT NOT NULL,
    owner_branch_id TEXT NOT NULL,
    first_position INTEGER NOT NULL CHECK (first_position > 0),
    last_position INTEGER NOT NULL CHECK (last_position >= first_position),
    parent_span_id TEXT,
    parent_position INTEGER CHECK (parent_position > 0 AND parent_position < first_position),
    CHECK ((parent_span_id IS NULL) = (parent_position IS NULL)),
    UNIQUE (id, session_id),
    UNIQUE (owner_branch_id, first_position),
    FOREIGN KEY (owner_branch_id, session_id) REFERENCES branches(id, session_id),
    FOREIGN KEY (parent_span_id, session_id) REFERENCES history_spans(id, session_id)
) STRICT;

CREATE TABLE items (
    id TEXT PRIMARY KEY NOT NULL,
    session_id TEXT NOT NULL,
    branch_id TEXT NOT NULL,
    position INTEGER CHECK (position > 0),
    kind TEXT NOT NULL,
    visibility TEXT NOT NULL CHECK (visibility IN ('public','private')),
    body TEXT NOT NULL,
    preview TEXT CHECK (visibility <> 'public' OR preview IS NOT NULL),
    provider TEXT,
    tool_receipt TEXT CHECK (
        tool_receipt IS NULL OR (
            kind='tool' AND visibility='public' AND position IS NOT NULL AND json_valid(tool_receipt)
        )
    ),
    tool_attachments TEXT NOT NULL DEFAULT '[]' CHECK (
        json_type(tool_attachments) IS 'array'
        AND (tool_attachments='[]' OR (kind='tool' AND visibility='public'
            AND json_extract(body,'$.detail.result.kind') IS 'output'))
    ),
    withdrawn_at TEXT CHECK (
        withdrawn_at IS NULL OR (kind='message' AND visibility='public' AND position IS NULL)
    ),
    response_budget TEXT CHECK (
        response_budget IS NULL OR (
            kind='provider_response' AND visibility='private' AND position IS NOT NULL
            AND json_extract(body,'$.ends_response') IS 1
            AND json_type(response_budget) IS 'object'
        )
    ),
    CHECK (kind <> 'tool' OR visibility <> 'public' OR (
        json_type(body,'$.member.background') IS NOT NULL
        AND json_type(body,'$.member.background') IN ('true','false')
        AND (json_extract(body,'$.member.background')=0 OR json_type(body,'$.member.parent_tool_id') IS 'text')
        AND json_type(body,'$.member.parent_tool_id') IS NOT NULL
        AND json_type(body,'$.member.parent_tool_id') IN ('null','text')
        AND json_type(preview,'$.parent_tool_id') IS json_type(body,'$.member.parent_tool_id')
        AND json_extract(body,'$.member.parent_tool_id') IS json_extract(preview,'$.parent_tool_id')
    )),
    CHECK (CASE
        WHEN kind <> 'message' THEN 1
        WHEN NOT json_valid(body) THEN 0
        WHEN json_extract(body,'$.source') IS 'plugin' THEN
            visibility='public' AND provider IS NULL AND json_valid(preview) IS 1
            AND json_extract(preview,'$.source') IS 'plugin'
            AND json_type(body,'$.attempt') IS 'integer'
            AND json_extract(body,'$.attempt') BETWEEN 1 AND 255
            AND json_extract(preview,'$.attempt') IS json_extract(body,'$.attempt')
        WHEN json_extract(body,'$.source') IS 'script' THEN
            visibility='public' AND provider IS NULL AND json_valid(preview) IS 1
            AND json_extract(preview,'$.source') IS 'script'
            AND json_type(body,'$.parent_tool_id') IS 'text'
            AND json_extract(preview,'$.parent_tool_id') IS json_extract(body,'$.parent_tool_id')
        WHEN json_extract(body,'$.source') IS NOT 'command_finished' THEN 1
        WHEN json_valid(preview) IS NOT 1 THEN 0
        ELSE visibility='public' AND provider IS NULL
            AND json_extract(preview,'$.source') IS 'command_finished'
            AND json_type(body,'$.command_id') IS 'text'
            AND json_extract(preview,'$.command_id') IS json_extract(body,'$.command_id')
            AND json_array_length(body,'$.content') IS 1
            AND json_extract(body,'$.content[0].kind') IS 'text'
    END),
    CHECK (kind <> 'context' OR
        (visibility = 'private' AND preview IS NULL) OR
        (visibility = 'public' AND json_array_length(preview) > 0)),
    UNIQUE (id, branch_id, session_id),
    UNIQUE (id, session_id),
    UNIQUE (branch_id, position),
    FOREIGN KEY (branch_id, session_id) REFERENCES branches(id, session_id)
) STRICT;

CREATE TABLE branch_marks (
    branch_id TEXT NOT NULL REFERENCES branches(id),
    position INTEGER NOT NULL CHECK (position > 0),
    kind TEXT NOT NULL CHECK (kind IN ('input_accepted','inputs_received','closed')),
    execution_id TEXT NOT NULL,
    result TEXT,
    elapsed_ms INTEGER CHECK (elapsed_ms IS NULL OR (kind='closed' AND elapsed_ms >= 0)),
    CHECK ((kind = 'closed') = (result IS NOT NULL)),
    PRIMARY KEY (branch_id, position)
) STRICT;

CREATE TABLE queue (
    session_id TEXT NOT NULL,
    branch_id TEXT NOT NULL,
    queue_order INTEGER NOT NULL CHECK (queue_order > 0),
    item_id TEXT NOT NULL UNIQUE,
    mode TEXT NOT NULL CHECK (mode IN ('followup','steer','inject')),
    promoted_for TEXT,
    PRIMARY KEY (branch_id, queue_order),
    FOREIGN KEY (item_id, branch_id, session_id) REFERENCES items(id, branch_id, session_id)
) STRICT;

CREATE TABLE session_starts (
    session_id TEXT PRIMARY KEY NOT NULL,
    project_id TEXT NOT NULL REFERENCES projects(id),
    model TEXT NOT NULL,
    branch_id TEXT NOT NULL,
    input_item_id TEXT NOT NULL, child_model TEXT,
    FOREIGN KEY (input_item_id,branch_id,session_id) REFERENCES items(id,branch_id,session_id)
) STRICT;

CREATE TABLE flat_agent_creations (
    child_id TEXT PRIMARY KEY NOT NULL REFERENCES sessions(id),
    parent_id TEXT NOT NULL REFERENCES sessions(id),
    source_branch_id TEXT NOT NULL,
    source_item_id TEXT NOT NULL,
    child_branch_id TEXT NOT NULL,
    input_item_id TEXT NOT NULL,
    spec TEXT NOT NULL CHECK (json_valid(spec)),
    CHECK (child_id <> parent_id),
    FOREIGN KEY (source_item_id, source_branch_id, parent_id) REFERENCES items(id, branch_id, session_id),
    FOREIGN KEY (input_item_id, child_branch_id, child_id) REFERENCES items(id, branch_id, session_id)
) STRICT;

CREATE INDEX flat_agent_creations_parent ON flat_agent_creations(parent_id, child_id);

CREATE TABLE session_workspaces (
    session_id TEXT PRIMARY KEY NOT NULL REFERENCES sessions(id),
    project_id TEXT NOT NULL REFERENCES projects(id),
    git_branch TEXT,
    worktree TEXT, git_base TEXT CHECK (git_base IS NULL OR git_branch IS NOT NULL),
    CHECK ((git_branch IS NULL) = (worktree IS NULL))
) STRICT;

CREATE INDEX session_worktrees ON session_workspaces(worktree) WHERE worktree IS NOT NULL;

CREATE TABLE bots (
    session_id TEXT PRIMARY KEY NOT NULL REFERENCES sessions(id),
    enabled INTEGER NOT NULL CHECK (enabled IN (0,1)),
    creation_spec TEXT NOT NULL CHECK (json_valid(creation_spec)),
    model_override TEXT
) STRICT;

CREATE TABLE bot_workspaces (
    project_id TEXT PRIMARY KEY NOT NULL REFERENCES projects(id),
    bot_id TEXT UNIQUE REFERENCES bots(session_id) ON DELETE SET NULL
) STRICT;

CREATE TABLE bot_allowed_projects (
    bot_id TEXT NOT NULL REFERENCES bots(session_id),
    project_id TEXT NOT NULL REFERENCES projects(id),
    PRIMARY KEY (bot_id, project_id)
) STRICT;

-- A creation receipt is not a parent edge. Retiring either endpoint removes
-- the receipt, never the independently owned project session.
CREATE TABLE project_agent_links (
    agent_id TEXT PRIMARY KEY NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    creator_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    plugin TEXT NOT NULL,
    initial_name TEXT NOT NULL
) STRICT;
CREATE INDEX project_agent_creator ON project_agent_links(creator_id, plugin);

-- Only an explicitly submitted project assignment can authorize a report.
CREATE TABLE project_reports (
    input_id TEXT PRIMARY KEY NOT NULL,
    agent_id TEXT NOT NULL REFERENCES project_agent_links(agent_id) ON DELETE CASCADE,
    bot_branch TEXT NOT NULL REFERENCES branches(id) ON DELETE CASCADE,
    execution_id TEXT UNIQUE,
    FOREIGN KEY(input_id,agent_id) REFERENCES items(id,session_id) ON DELETE CASCADE
) STRICT;
CREATE INDEX project_reports_agent ON project_reports(agent_id);

CREATE TABLE bot_schedules (
    id TEXT PRIMARY KEY NOT NULL,
    bot_id TEXT NOT NULL REFERENCES bots(session_id) ON DELETE CASCADE,
    config TEXT NOT NULL CHECK (json_valid(config)),
    code_state TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(code_state)),
    next_at INTEGER NOT NULL,
    revision INTEGER NOT NULL CHECK (revision > 0)
) STRICT;

CREATE INDEX bot_schedules_bot_id ON bot_schedules(bot_id, id);

CREATE INDEX bot_schedules_next_at ON bot_schedules(next_at, id);

CREATE TABLE bot_schedule_runs (
    schedule_id TEXT NOT NULL REFERENCES bot_schedules(id) ON DELETE CASCADE,
    scheduled_at INTEGER NOT NULL,
    started_at INTEGER,
    finished_at INTEGER,
    result TEXT NOT NULL CHECK (json_valid(result)),
    stdout TEXT NOT NULL DEFAULT '',
    stderr TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (schedule_id, scheduled_at)
) STRICT;

CREATE UNIQUE INDEX bot_schedule_runs_unfinished ON bot_schedule_runs(schedule_id)
    WHERE finished_at IS NULL;

CREATE VIEW flat_span_cuts AS
    SELECT s.id AS span_id, s.session_id, i.position
    FROM history_spans s JOIN items i ON i.branch_id=s.owner_branch_id AND i.session_id=s.session_id
        AND i.position BETWEEN s.first_position AND s.last_position
    UNION ALL
    SELECT s.id, s.session_id, m.position
    FROM history_spans s JOIN branch_marks m ON m.branch_id=s.owner_branch_id
        AND m.position BETWEEN s.first_position AND s.last_position;

CREATE TRIGGER branch_head_insert BEFORE INSERT ON branches
WHEN NEW.head_position IS NOT NULL AND NOT EXISTS (
    SELECT 1 FROM flat_span_cuts WHERE span_id=NEW.head_span_id AND session_id=NEW.session_id AND position=NEW.head_position
) BEGIN SELECT RAISE(ABORT, 'invalid branch head cut'); END;

CREATE TRIGGER branch_head_update BEFORE UPDATE OF head_span_id, head_position, session_id ON branches
WHEN NEW.head_position IS NOT NULL AND NOT EXISTS (
    SELECT 1 FROM flat_span_cuts WHERE span_id=NEW.head_span_id AND session_id=NEW.session_id AND position=NEW.head_position
) BEGIN SELECT RAISE(ABORT, 'invalid branch head cut'); END;

CREATE TRIGGER span_insert BEFORE INSERT ON history_spans BEGIN
    SELECT RAISE(ABORT, 'invalid parent cut') WHERE NEW.parent_position IS NOT NULL AND NOT EXISTS (
        SELECT 1 FROM flat_span_cuts WHERE span_id=NEW.parent_span_id AND session_id=NEW.session_id AND position=NEW.parent_position
    );
    SELECT RAISE(ABORT, 'overlapping spans') WHERE EXISTS (
        SELECT 1 FROM history_spans WHERE owner_branch_id=NEW.owner_branch_id
        AND first_position<=NEW.last_position AND last_position>=NEW.first_position
    );
END;

CREATE TRIGGER span_extend BEFORE UPDATE ON history_spans BEGIN
    SELECT RAISE(ABORT, 'immutable span prefix') WHERE NEW.id IS NOT OLD.id OR NEW.session_id IS NOT OLD.session_id
        OR NEW.owner_branch_id IS NOT OLD.owner_branch_id OR NEW.first_position IS NOT OLD.first_position
        OR NEW.parent_span_id IS NOT OLD.parent_span_id OR NEW.parent_position IS NOT OLD.parent_position
        OR NEW.last_position<OLD.last_position;
    SELECT RAISE(ABORT, 'overlapping spans') WHERE EXISTS (
        SELECT 1 FROM history_spans WHERE owner_branch_id=NEW.owner_branch_id AND id<>OLD.id
        AND first_position<=NEW.last_position AND last_position>=NEW.first_position
    );
END;

CREATE TRIGGER item_insert BEFORE INSERT ON items
WHEN NEW.position IS NOT NULL AND EXISTS (
    SELECT 1 FROM branch_marks WHERE branch_id=NEW.branch_id AND position=NEW.position
) BEGIN SELECT RAISE(ABORT, 'position already has a mark'); END;

CREATE TRIGGER item_update BEFORE UPDATE ON items BEGIN
    SELECT RAISE(ABORT, 'immutable confirmed Item') WHERE OLD.position IS NOT NULL;
    SELECT RAISE(ABORT, 'claim must remove queue entry first') WHERE NEW.position IS NOT NULL
        AND EXISTS (SELECT 1 FROM queue WHERE item_id=OLD.id);
    SELECT RAISE(ABORT, 'position already has a mark') WHERE NEW.position IS NOT NULL
        AND EXISTS (SELECT 1 FROM branch_marks WHERE branch_id=NEW.branch_id AND position=NEW.position);
    SELECT RAISE(ABORT, 'queued Item must remain public text') WHERE (NEW.kind<>'message' OR NEW.visibility<>'public')
        AND EXISTS (SELECT 1 FROM queue WHERE item_id=OLD.id);
END;

CREATE TRIGGER mark_insert BEFORE INSERT ON branch_marks
WHEN EXISTS (SELECT 1 FROM items WHERE branch_id=NEW.branch_id AND position=NEW.position)
BEGIN SELECT RAISE(ABORT, 'position already has an Item'); END;

CREATE TRIGGER mark_update BEFORE UPDATE ON branch_marks
BEGIN SELECT RAISE(ABORT, 'immutable branch mark'); END;

CREATE TRIGGER queue_insert BEFORE INSERT ON queue
WHEN NOT EXISTS (SELECT 1 FROM items WHERE id=NEW.item_id AND branch_id=NEW.branch_id
    AND session_id=NEW.session_id AND position IS NULL AND kind='message' AND visibility='public')
BEGIN SELECT RAISE(ABORT, 'queue requires an unpositioned public message'); END;

CREATE TRIGGER queue_identity BEFORE UPDATE OF session_id, branch_id, queue_order, item_id ON queue
BEGIN SELECT RAISE(ABORT, 'immutable queue identity'); END;

CREATE TABLE preferences(key TEXT PRIMARY KEY,value TEXT NOT NULL);

CREATE TABLE item_images (
    item_id TEXT NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    content_index INTEGER NOT NULL CHECK (content_index BETWEEN 0 AND 63),
    data BLOB NOT NULL CHECK (length(data) BETWEEN 1 AND 8388608),
    PRIMARY KEY (item_id, content_index)
) STRICT;

CREATE TRIGGER item_image_update BEFORE UPDATE ON item_images
BEGIN SELECT RAISE(ABORT, 'immutable attachment'); END;

CREATE TRIGGER queue_not_withdrawn BEFORE INSERT ON queue
WHEN EXISTS (SELECT 1 FROM items WHERE id=NEW.item_id AND withdrawn_at IS NOT NULL)
BEGIN SELECT RAISE(ABORT, 'withdrawn Item cannot be queued'); END;

CREATE TRIGGER item_withdrawal BEFORE UPDATE OF withdrawn_at ON items
WHEN OLD.withdrawn_at IS NOT NULL OR EXISTS (SELECT 1 FROM queue WHERE item_id=OLD.id)
BEGIN SELECT RAISE(ABORT, 'withdrawal requires removing the queue entry first'); END;

CREATE TRIGGER item_image_slot BEFORE INSERT ON item_images
WHEN NOT EXISTS (
    SELECT 1 FROM items WHERE id=NEW.item_id AND visibility='public' AND (
        (kind='message' AND position IS NULL
            AND json_extract(body,'$.source') IN ('user','agent_finished')
            AND json_extract(body,'$.content[' || NEW.content_index || '].kind')='image')
        OR (kind='tool'
            AND json_extract(tool_attachments,'$[' || NEW.content_index || '].kind')='image')
    )
) BEGIN SELECT RAISE(ABORT, 'attachment requires an original image slot'); END;
