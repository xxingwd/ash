CREATE TABLE branches (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED,
    fork TEXT CHECK(fork IS NULL OR json_valid(fork)),
    head TEXT CHECK(head IS NULL OR json_valid(head)),
    request TEXT NOT NULL CHECK(json_valid(request)),
    provider_floor TEXT CHECK(provider_floor IS NULL OR json_valid(provider_floor)),
    next_queue INTEGER NOT NULL CHECK(next_queue>0),
    rowid_ordered INTEGER NOT NULL DEFAULT 0 CHECK(rowid_ordered IN (0,1)),
    head_kind TEXT GENERATED ALWAYS AS (json_extract(head,'$.kind')) VIRTUAL,
    head_turn_id TEXT GENERATED ALWAYS AS (CASE WHEN head_kind='running' THEN json_extract(head,'$.turn_id') ELSE json_extract(head,'$.cursor.turn_id') END) VIRTUAL,
    head_item_id TEXT GENERATED ALWAYS AS (json_extract(head,'$.cursor.item_id')) VIRTUAL,
    fork_turn_id TEXT GENERATED ALWAYS AS (json_extract(fork,'$.turn_id')) VIRTUAL,
    fork_item_id TEXT GENERATED ALWAYS AS (json_extract(fork,'$.item_id')) VIRTUAL,
    provider_turn_id TEXT GENERATED ALWAYS AS (json_extract(provider_floor,'$.turn_id')) VIRTUAL,
    provider_item_id TEXT GENERATED ALWAYS AS (json_extract(provider_floor,'$.item_id')) VIRTUAL,
    UNIQUE(id,session_id),
    FOREIGN KEY(head_turn_id,session_id) REFERENCES turns(id,session_id) DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY(head_item_id,head_turn_id,session_id) REFERENCES items(id,turn_id,session_id) DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY(fork_turn_id,session_id) REFERENCES turns(id,session_id) DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY(fork_item_id,fork_turn_id,session_id) REFERENCES items(id,turn_id,session_id) DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY(provider_turn_id,session_id) REFERENCES turns(id,session_id) DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY(provider_item_id,provider_turn_id,session_id) REFERENCES items(id,turn_id,session_id) DEFERRABLE INITIALLY DEFERRED,
    CHECK((head IS NULL OR (head_turn_id IS NOT NULL AND (
        (head_kind='running' AND head_item_id IS NULL)
        OR (head_kind='fixed' AND ((json_extract(head,'$.cursor.kind')='end_of_turn' AND head_item_id IS NULL)
            OR (json_extract(head,'$.cursor.kind')='through_item' AND head_item_id IS NOT NULL)))
    ))) IS TRUE),
    CHECK((fork IS NULL OR (fork_turn_id IS NOT NULL AND (
        (json_extract(fork,'$.kind')='end_of_turn' AND fork_item_id IS NULL)
        OR (json_extract(fork,'$.kind')='through_item' AND fork_item_id IS NOT NULL)
    ))) IS TRUE),
    CHECK((provider_floor IS NULL OR (provider_turn_id IS NOT NULL AND (
        (json_extract(provider_floor,'$.kind')='through_turn' AND provider_item_id IS NULL)
        OR (json_extract(provider_floor,'$.kind')='through_item' AND provider_item_id IS NOT NULL)
    ))) IS TRUE)
);
CREATE INDEX branches_session ON branches(session_id,id);
CREATE TABLE host_operations (
    owner_session TEXT NOT NULL REFERENCES sessions(id) DEFERRABLE INITIALLY DEFERRED,
    operation_id TEXT NOT NULL,
    request TEXT NOT NULL CHECK(json_valid(request)),
    receipt TEXT NOT NULL CHECK(json_valid(receipt)),
    PRIMARY KEY(owner_session,operation_id)
);
