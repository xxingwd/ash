-- Existing creation identities, not a second task queue or execution ledger.
CREATE TABLE agent_creations (
    session_id TEXT PRIMARY KEY REFERENCES sessions(id) DEFERRABLE INITIALLY DEFERRED,
    source_session TEXT NOT NULL REFERENCES sessions(id) DEFERRABLE INITIALLY DEFERRED,
    source TEXT NOT NULL CHECK(json_valid(source)),
    input_id TEXT NOT NULL,
    request TEXT NOT NULL CHECK(json_valid(request)),
    source_kind TEXT GENERATED ALWAYS AS (json_extract(source,'$.kind')) VIRTUAL NOT NULL
        CHECK(source_kind IN ('tool','host')),
    tool_turn_id TEXT GENERATED ALWAYS AS (json_extract(source,'$.invocation.turn_id')) VIRTUAL,
    tool_item_id TEXT GENERATED ALWAYS AS (json_extract(source,'$.invocation.tool_item_id')) VIRTUAL,
    operation_id TEXT GENERATED ALWAYS AS (json_extract(source,'$.operation_id')) VIRTUAL,
    host_source_item_id TEXT GENERATED ALWAYS AS (json_extract(source,'$.source.item_id')) VIRTUAL,
    UNIQUE(source_session,tool_item_id),
    UNIQUE(source_session,operation_id),
    FOREIGN KEY(input_id,session_id) REFERENCES items(id,session_id) DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY(tool_turn_id,source_session) REFERENCES turns(id,session_id) DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY(source_session,operation_id) REFERENCES host_operations(owner_session,operation_id) DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY(host_source_item_id,source_session) REFERENCES items(id,session_id) DEFERRABLE INITIALLY DEFERRED,
    CHECK((
        (source_kind='tool' AND operation_id IS NULL AND host_source_item_id IS NULL
            AND json_type(source,'$.invocation.session_id')='text'
            AND json_extract(source,'$.invocation.session_id')=source_session
            AND json_type(source,'$.invocation.turn_id')='text'
            AND json_type(source,'$.invocation.tool_item_id')='text'
            AND tool_turn_id IS NOT NULL AND tool_item_id IS NOT NULL)
        OR (source_kind='host' AND tool_turn_id IS NULL AND tool_item_id IS NULL
            AND json_type(source,'$.operation_id')='text' AND operation_id IS NOT NULL
            AND json_type(source,'$.source.session_id')='text'
            AND json_extract(source,'$.source.session_id')=source_session
            AND json_type(source,'$.source.item_id')='text' AND host_source_item_id IS NOT NULL
            AND json_type(source,'$.source.content_index')='null')
    ) IS TRUE)
);
CREATE TRIGGER agent_creation_identity BEFORE INSERT ON agent_creations WHEN EXISTS(
    SELECT 1 FROM agent_creations WHERE session_id=NEW.session_id
        OR (source_session=NEW.source_session AND tool_item_id=NEW.tool_item_id)
        OR (source_session=NEW.source_session AND operation_id=NEW.operation_id)
) BEGIN
    SELECT RAISE(ABORT,'creation identity cannot be replaced');
END;
CREATE TRIGGER agent_creation_immutable BEFORE UPDATE ON agent_creations BEGIN
    SELECT RAISE(ABORT,'creation identity and request are immutable');
END;
