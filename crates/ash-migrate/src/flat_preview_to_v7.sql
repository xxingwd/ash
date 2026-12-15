-- Old preview withdrawals had no recorded time. Do not synthesize one.
ALTER TABLE items ADD COLUMN withdrawn_at TEXT CHECK (
    withdrawn_at IS NULL OR (kind='message' AND visibility='public' AND position IS NULL)
);
CREATE TRIGGER queue_not_withdrawn BEFORE INSERT ON queue
WHEN EXISTS (SELECT 1 FROM items WHERE id=NEW.item_id AND withdrawn_at IS NOT NULL)
BEGIN SELECT RAISE(ABORT, 'withdrawn Item cannot be queued'); END;
CREATE TRIGGER item_withdrawal BEFORE UPDATE OF withdrawn_at ON items
WHEN OLD.withdrawn_at IS NOT NULL OR EXISTS (SELECT 1 FROM queue WHERE item_id=OLD.id)
BEGIN SELECT RAISE(ABORT, 'withdrawal requires removing the queue entry first'); END;
