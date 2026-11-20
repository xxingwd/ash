CREATE TABLE session_workspaces(
 session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
 project_id TEXT NOT NULL REFERENCES projects(id)
);
