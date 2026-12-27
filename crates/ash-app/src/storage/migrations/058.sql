-- Only an explicitly submitted project assignment can authorize a report.
CREATE TABLE project_reports (
    input_id TEXT PRIMARY KEY NOT NULL,
    agent_id TEXT NOT NULL REFERENCES project_agent_links(agent_id) ON DELETE CASCADE,
    bot_branch TEXT NOT NULL REFERENCES branches(id) ON DELETE CASCADE,
    execution_id TEXT UNIQUE,
    FOREIGN KEY(input_id,agent_id) REFERENCES items(id,session_id) ON DELETE CASCADE
) STRICT;
CREATE INDEX project_reports_agent ON project_reports(agent_id);
