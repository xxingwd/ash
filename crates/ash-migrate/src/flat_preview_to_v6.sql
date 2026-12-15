-- Existing tool results were text-only. Keep their confirmed bodies immutable.
ALTER TABLE items ADD COLUMN tool_attachments TEXT NOT NULL DEFAULT '[]' CHECK (
    json_type(tool_attachments) IS 'array'
    AND (tool_attachments='[]' OR (kind='tool' AND visibility='public'
        AND json_extract(body,'$.detail.result.kind') IS 'output'))
);

DROP TRIGGER item_image_slot;
CREATE TRIGGER item_image_slot BEFORE INSERT ON item_images
WHEN NOT EXISTS (
    SELECT 1 FROM items WHERE id=NEW.item_id AND (
        (kind='message' AND position IS NULL AND json_extract(body,'$.source')='user'
            AND json_extract(body,'$.content[' || NEW.content_index || '].kind')='image')
        OR (kind='tool' AND visibility='public'
            AND json_extract(tool_attachments,'$[' || NEW.content_index || '].kind')='image')
    )
) BEGIN SELECT RAISE(ABORT, 'attachment requires an original image slot'); END;
