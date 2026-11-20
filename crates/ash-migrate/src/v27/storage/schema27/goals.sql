CREATE TABLE goals(
 session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
 revision INTEGER NOT NULL CHECK(revision>0),
 goal TEXT CHECK(goal IS NULL OR json_valid(goal)),
 updated_by TEXT CHECK(updated_by IS NULL OR json_valid(updated_by))
);
