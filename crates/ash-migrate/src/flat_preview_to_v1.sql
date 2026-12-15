ALTER TABLE branch_marks ADD COLUMN elapsed_ms INTEGER
    CHECK (elapsed_ms IS NULL OR (kind='closed' AND elapsed_ms >= 0));

CREATE TABLE preferences(key TEXT PRIMARY KEY,value TEXT NOT NULL);

DROP TRIGGER item_image_slot;
DROP TRIGGER item_image_update;
ALTER TABLE item_images RENAME TO item_images_v0;
CREATE TABLE item_images (
    item_id TEXT NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    content_index INTEGER NOT NULL CHECK (content_index BETWEEN 0 AND 63),
    data BLOB NOT NULL CHECK (length(data) BETWEEN 1 AND 8388608),
    PRIMARY KEY (item_id, content_index)
) STRICT;
-- Confirmed attachments already have a position; the admission trigger only
-- applies to new inserts. Preserve all stored bytes before restoring it.
INSERT INTO item_images(item_id,content_index,data)
    SELECT item_id,content_index,data FROM item_images_v0;
DROP TABLE item_images_v0;
CREATE TRIGGER item_image_slot BEFORE INSERT ON item_images
WHEN NOT EXISTS (
    SELECT 1 FROM items WHERE id=NEW.item_id AND kind='message' AND position IS NULL
        AND json_extract(body,'$.source')='user'
        AND json_extract(body,'$.content[' || NEW.content_index || '].kind')='image'
) BEGIN SELECT RAISE(ABORT, 'attachment requires an original image slot'); END;
CREATE TRIGGER item_image_update BEFORE UPDATE ON item_images
BEGIN SELECT RAISE(ABORT, 'immutable attachment'); END;
