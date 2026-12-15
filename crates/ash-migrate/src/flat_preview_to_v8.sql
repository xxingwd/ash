-- Keep old opaque provenance on its original Item, separate from reusable
-- provider atoms. No runtime request may read this imported payload.
ALTER TABLE items ADD COLUMN imported_provider TEXT CHECK (
    imported_provider IS NULL OR (position IS NOT NULL AND json_type(imported_provider) IS 'object')
);
ALTER TABLE items ADD COLUMN response_budget TEXT CHECK (
    response_budget IS NULL OR (
        kind='provider_response' AND visibility='private' AND position IS NOT NULL
        AND json_extract(body,'$.ends_response') IS 1
        AND json_type(response_budget) IS 'object'
    )
);
CREATE TRIGGER item_confirmed_response_facts BEFORE UPDATE OF imported_provider, response_budget ON items
WHEN OLD.position IS NOT NULL AND (
    OLD.imported_provider IS NOT NEW.imported_provider OR OLD.response_budget IS NOT NEW.response_budget
)
BEGIN SELECT RAISE(ABORT, 'confirmed response facts are immutable'); END;
