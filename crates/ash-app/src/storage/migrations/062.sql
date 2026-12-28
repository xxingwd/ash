ALTER TABLE session_workspaces ADD COLUMN git_base TEXT CHECK (git_base IS NULL OR git_branch IS NOT NULL);
