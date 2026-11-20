-- Target facts only. This schema is instantiated in a separate candidate database,
-- never alongside Message/Part tables in the production data directory.
CREATE TABLE turns (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    branch_id TEXT NOT NULL,
    created_at TEXT NOT NULL,
    state TEXT NOT NULL CHECK(json_valid(state)),
    state_kind TEXT GENERATED ALWAYS AS (json_extract(state,'$.kind')) VIRTUAL NOT NULL
        CHECK(state_kind IN ('pending','withdrawn','running','finished')),
    execution_kind TEXT GENERATED ALWAYS AS (json_extract(state,'$.execution')) VIRTUAL,
    first_item_id TEXT GENERATED ALWAYS AS (json_extract(state,'$.first_item')) VIRTUAL,
    parent_kind TEXT GENERATED ALWAYS AS (json_extract(state,'$.parent.kind')) VIRTUAL,
    parent_turn_id TEXT GENERATED ALWAYS AS (json_extract(state,'$.parent.turn_id')) VIRTUAL,
    parent_item_id TEXT GENERATED ALWAYS AS (json_extract(state,'$.parent.item_id')) VIRTUAL,
    consumed_through TEXT GENERATED ALWAYS AS (json_extract(state,'$.consumed_through')) VIRTUAL,
    UNIQUE(id,session_id),
    FOREIGN KEY(branch_id,session_id) REFERENCES branches(id,session_id) DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY(session_id) REFERENCES sessions(id) ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY(parent_turn_id,session_id) REFERENCES turns(id,session_id)
        DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY(parent_item_id,parent_turn_id,session_id) REFERENCES items(id,turn_id,session_id)
        DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY(first_item_id,id,session_id) REFERENCES items(id,turn_id,session_id)
        DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY(consumed_through,id,session_id) REFERENCES items(id,turn_id,session_id)
        DEFERRABLE INITIALLY DEFERRED,
    CHECK(parent_turn_id IS NULL OR parent_turn_id<>id),
    CHECK((
        (state_kind IN ('pending','withdrawn') AND first_item_id IS NOT NULL
            AND json_type(state,'$.first_item')='text'
            AND json_type(state,'$.execution') IS NULL
            AND json_type(state,'$.parent') IS NULL
            AND json_type(state,'$.started_at') IS NULL
            AND json_type(state,'$.finished_at') IS NULL
            AND json_type(state,'$.result') IS NULL
            AND json_type(state,'$.usage') IS NULL
            AND json_type(state,'$.consumed_through') IS NULL
            AND (state_kind='pending' OR json_type(state,'$.at')='text'))
        OR (state_kind IN ('running','finished') AND first_item_id IS NULL
            AND json_type(state,'$.first_item') IS NULL
            AND execution_kind IS NOT NULL AND execution_kind IN ('conversation','compaction')
            AND json_type(state,'$.started_at')='text'
            AND json_type(state,'$.usage.input_tokens')='integer'
            AND json_extract(state,'$.usage.input_tokens')>=0
            AND json_type(state,'$.usage.output_tokens')='integer'
            AND json_extract(state,'$.usage.output_tokens')>=0
            AND json_type(state,'$.usage.generation_ms')='integer'
            AND json_extract(state,'$.usage.generation_ms')>=0
            AND ((parent_kind IS NULL AND json_type(state,'$.parent')='null')
                OR (parent_kind='end_of_turn' AND parent_turn_id IS NOT NULL AND parent_item_id IS NULL)
                OR (parent_kind='through_item' AND parent_turn_id IS NOT NULL AND parent_item_id IS NOT NULL))
            AND ((state_kind='running' AND json_type(state,'$.finished_at') IS NULL AND json_type(state,'$.result') IS NULL)
                OR (state_kind='finished' AND json_type(state,'$.finished_at')='text'
                    AND json_extract(state,'$.finished_at')>=json_extract(state,'$.started_at')
                    AND json_type(state,'$.result.kind')='text'
                    AND json_extract(state,'$.result.kind') IN ('yielded','stopped','cancelled','interrupted','truncated','failed'))))
    ) IS TRUE)
);
CREATE INDEX turns_session ON turns(session_id,id);
CREATE INDEX turns_session_order ON turns(session_id);
CREATE INDEX turns_branch_state ON turns(session_id,branch_id,state_kind);
CREATE UNIQUE INDEX turns_running ON turns(session_id) WHERE state_kind='running';
CREATE TABLE items (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    turn_id TEXT NOT NULL,
    position INTEGER NOT NULL CHECK(position>=0),
    body TEXT NOT NULL CHECK(json_valid(body)),
    provider TEXT CHECK(provider IS NULL OR json_valid(provider)),
    kind TEXT GENERATED ALWAYS AS (json_extract(body,'$.kind')) VIRTUAL NOT NULL
        CHECK(kind IN ('message','reasoning','tool','context','context_baseline','summary','response_end','continuation_reset')),
    UNIQUE(turn_id,position),
    UNIQUE(id,turn_id,session_id),
    UNIQUE(id,session_id),
    FOREIGN KEY(turn_id,session_id) REFERENCES turns(id,session_id)
        ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED
);
CREATE INDEX items_turn ON items(turn_id,position);
CREATE TABLE item_images (
    item_id TEXT NOT NULL REFERENCES items(id) ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED,
    content_index INTEGER NOT NULL CHECK(content_index>=0),
    data BLOB NOT NULL CHECK(typeof(data)='blob' AND length(data)>0),
    PRIMARY KEY(item_id,content_index)
);
CREATE TABLE goals (
    session_id TEXT PRIMARY KEY REFERENCES sessions(id) DEFERRABLE INITIALLY DEFERRED,
    revision INTEGER NOT NULL CHECK(revision>0),
    goal TEXT CHECK(goal IS NULL OR json_valid(goal)),
    updated_by TEXT CHECK(updated_by IS NULL OR json_valid(updated_by))
);
CREATE TRIGGER items_identity BEFORE INSERT ON items WHEN EXISTS(
    SELECT 1 FROM items WHERE id=NEW.id OR (turn_id=NEW.turn_id AND position=NEW.position)
) BEGIN
    SELECT RAISE(ABORT,'confirmed item identity or position cannot be replaced');
END;
CREATE TRIGGER items_retain BEFORE DELETE ON items WHEN EXISTS(SELECT 1 FROM sessions WHERE id=OLD.session_id) BEGIN
    SELECT RAISE(ABORT,'confirmed item content cannot be removed');
END;
CREATE TRIGGER items_immutable BEFORE UPDATE ON items BEGIN
    SELECT CASE WHEN NEW.id IS NOT OLD.id OR NEW.session_id IS NOT OLD.session_id
        OR NEW.body IS NOT OLD.body OR NEW.provider IS NOT OLD.provider
        THEN RAISE(ABORT,'confirmed item content is immutable') END;
    SELECT CASE WHEN NEW.turn_id IS NOT OLD.turn_id OR NEW.position IS NOT OLD.position THEN
        CASE WHEN (
            OLD.kind='message' AND json_type(OLD.body,'$.submission')='object'
            AND json_extract(OLD.body,'$.source.kind')<>'assistant'
            AND OLD.position=0 AND OLD.turn_id<>NEW.turn_id
            AND EXISTS(SELECT 1 FROM turns source JOIN turns target
                ON source.session_id=target.session_id AND source.branch_id=target.branch_id
                WHERE source.id=OLD.turn_id AND source.session_id=OLD.session_id
                    AND source.state_kind='pending' AND source.first_item_id=OLD.id
                    AND source.branch_id=json_extract(OLD.body,'$.submission.original_branch_id')
                    AND target.id=NEW.turn_id AND target.state_kind='running')
        ) IS NOT TRUE THEN RAISE(ABORT,'only an unconsumed pending input may move') END
    END;
END;
CREATE TRIGGER item_images_identity BEFORE INSERT ON item_images WHEN EXISTS(
    SELECT 1 FROM item_images WHERE item_id=NEW.item_id AND content_index=NEW.content_index
) BEGIN
    SELECT RAISE(ABORT,'confirmed image content cannot be replaced');
END;
CREATE TRIGGER item_images_immutable BEFORE UPDATE ON item_images BEGIN
    SELECT RAISE(ABORT,'confirmed image content is immutable');
END;
CREATE TRIGGER item_images_retain BEFORE DELETE ON item_images WHEN EXISTS(SELECT 1 FROM items WHERE id=OLD.item_id) BEGIN
    SELECT RAISE(ABORT,'confirmed image content cannot be removed');
END;
