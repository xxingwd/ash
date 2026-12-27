-- A creation receipt is not a parent edge. Retiring either endpoint removes
-- the receipt, never the independently owned project session.
CREATE TABLE project_agent_links (
    agent_id TEXT PRIMARY KEY NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    creator_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    plugin TEXT NOT NULL,
    initial_name TEXT NOT NULL
) STRICT;
CREATE INDEX project_agent_creator ON project_agent_links(creator_id, plugin);
