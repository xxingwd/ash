ALTER TABLE plugin_state RENAME TO old_plugin_state;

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

CREATE TRIGGER discard_idle_on_input AFTER UPDATE OF queue_version ON branches
WHEN NEW.queue_version<>OLD.queue_version
BEGIN
    DELETE FROM plugin_idle WHERE session_id=NEW.session_id;
END;

-- Version 54 stored one document per plugin and root. Task boards become
-- individual keys in the same order that ash-task uses for reads and writes.
INSERT INTO plugin_scopes(plugin, session_id, shared, revision)
SELECT plugin, root_id, 1, revision FROM old_plugin_state;

INSERT INTO plugin_state(scope, key, body)
SELECT s.id, 'state', old.body
FROM old_plugin_state old
JOIN plugin_scopes s ON s.session_id=old.root_id AND s.plugin=old.plugin
WHERE old.plugin <> 'task';

INSERT INTO plugin_state(scope, key, body)
SELECT s.id,
       CASE WHEN task.type='object'
                 AND json_type(task.value,'$.id')='integer'
                 AND task.value->>'$.id'=task.key+1
            THEN printf('%010d',task.key+1) END,
       task.value
FROM old_plugin_state old
JOIN plugin_scopes s ON s.session_id=old.root_id AND s.plugin=old.plugin
JOIN json_each(CASE WHEN json_type(old.body)='array' THEN old.body ELSE '[null]' END) task
WHERE old.plugin='task';

DROP TABLE old_plugin_state;
