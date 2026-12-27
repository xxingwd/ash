CREATE TABLE session_child_models (
    session_id TEXT PRIMARY KEY NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    model TEXT NOT NULL CHECK (length(model)>0)
) STRICT;
