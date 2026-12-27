CREATE TABLE sessions(id TEXT PRIMARY KEY, selected_branch_id TEXT NOT NULL,
        execution_id TEXT, execution_branch_id TEXT, dispatch_state TEXT NOT NULL,
        last_result TEXT, consumed_through INTEGER, started_at TEXT,
        root_id TEXT, parent_id TEXT, revision INTEGER NOT NULL DEFAULT 0, config TEXT NOT NULL DEFAULT '{}');
    CREATE TABLE session_child_models(session_id TEXT PRIMARY KEY, model TEXT NOT NULL);
    CREATE TABLE bots(session_id TEXT PRIMARY KEY, enabled INTEGER NOT NULL);
CREATE TABLE project_reports(input_id TEXT PRIMARY KEY, agent_id TEXT NOT NULL, bot_branch TEXT NOT NULL, execution_id TEXT UNIQUE);
    CREATE TABLE branches(id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
        head_span_id TEXT, head_position INTEGER, history_head INTEGER,
        next_position INTEGER NOT NULL, queue_version INTEGER NOT NULL, next_queue INTEGER NOT NULL, resume_through INTEGER NOT NULL DEFAULT 0, provider_floor INTEGER);
    CREATE TABLE history_spans(id TEXT PRIMARY KEY, session_id TEXT NOT NULL, owner_branch_id TEXT NOT NULL,
        first_position INTEGER NOT NULL, last_position INTEGER NOT NULL, parent_span_id TEXT, parent_position INTEGER);
    CREATE TABLE items(id TEXT PRIMARY KEY, session_id TEXT NOT NULL, branch_id TEXT NOT NULL,
        position INTEGER, kind TEXT NOT NULL, visibility TEXT NOT NULL, body TEXT NOT NULL, preview TEXT, provider TEXT, tool_receipt TEXT, tool_attachments TEXT NOT NULL DEFAULT '[]', withdrawn_at TEXT, response_budget TEXT,
        UNIQUE(branch_id, position));
    CREATE TABLE branch_marks(branch_id TEXT NOT NULL, position INTEGER NOT NULL, kind TEXT NOT NULL, execution_id TEXT, result TEXT, elapsed_ms INTEGER,
        PRIMARY KEY(branch_id, position));
    CREATE TABLE queue(session_id TEXT NOT NULL, branch_id TEXT NOT NULL, queue_order INTEGER NOT NULL,
        item_id TEXT NOT NULL UNIQUE, mode TEXT NOT NULL, promoted_for TEXT, PRIMARY KEY(branch_id, queue_order));
    CREATE TABLE plugin_idle(session_id TEXT PRIMARY KEY, execution_id TEXT NOT NULL UNIQUE, reason TEXT NOT NULL, attempt INTEGER NOT NULL);
