ALTER TABLE session_workspaces RENAME TO old_session_workspaces;

CREATE TABLE session_workspaces (
    session_id TEXT PRIMARY KEY NOT NULL REFERENCES sessions(id),
    project_id TEXT NOT NULL REFERENCES projects(id),
    git_branch TEXT,
    worktree TEXT,
    CHECK ((git_branch IS NULL) = (worktree IS NULL))
) STRICT;

CREATE INDEX session_worktrees ON session_workspaces(worktree) WHERE worktree IS NOT NULL;

INSERT INTO session_workspaces(session_id, project_id)
SELECT session_id, project_id FROM old_session_workspaces;

DROP TABLE old_session_workspaces;
