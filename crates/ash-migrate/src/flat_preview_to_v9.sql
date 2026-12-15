-- Historical summary duration is distinct from whole-execution elapsed_ms.
ALTER TABLE items ADD COLUMN summary_elapsed_seconds INTEGER CHECK (
    summary_elapsed_seconds IS NULL OR (kind='summary' AND visibility='public' AND summary_elapsed_seconds>=0)
);
-- A separately confirmed frozen baseline has its own private Item identity.
CREATE TRIGGER summary_baseline_shape BEFORE INSERT ON items
WHEN NEW.kind='summary_baseline' AND (
    NEW.visibility<>'private' OR NEW.preview IS NOT NULL OR NEW.provider IS NOT NULL
    OR json_type(NEW.body,'$.values') IS NOT 'array' OR json_type(NEW.body,'$.system') IS NOT 'text'
)
BEGIN SELECT RAISE(ABORT, 'invalid private summary baseline'); END;
