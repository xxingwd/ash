-- Frozen app schema 18, before persistent project ordering.
CREATE TABLE projects(id TEXT PRIMARY KEY,directory TEXT NOT NULL UNIQUE,name TEXT,archived INTEGER NOT NULL DEFAULT 0 CHECK(archived IN(0,1)));
CREATE TABLE preferences(key TEXT PRIMARY KEY,value TEXT NOT NULL);
CREATE TABLE sessions(
 id TEXT PRIMARY KEY,project_id TEXT NOT NULL REFERENCES projects(id),
 parent_id TEXT REFERENCES sessions(id),root_id TEXT NOT NULL REFERENCES sessions(id) DEFERRABLE INITIALLY DEFERRED,
 selected_branch_id TEXT NOT NULL,name TEXT NOT NULL,title TEXT,config TEXT NOT NULL,
 archived INTEGER NOT NULL DEFAULT 0 CHECK(archived IN(0,1)),revision INTEGER NOT NULL DEFAULT 0,origin TEXT,created_at TEXT NOT NULL,updated_at TEXT NOT NULL,
 FOREIGN KEY(selected_branch_id,id) REFERENCES branches(id,session_id) DEFERRABLE INITIALLY DEFERRED,
 CHECK((parent_id IS NULL AND id=root_id) OR (parent_id IS NOT NULL AND id!=root_id AND id!=parent_id))
);
CREATE INDEX sessions_project ON sessions(project_id,id);
CREATE INDEX sessions_root ON sessions(root_id,id);
