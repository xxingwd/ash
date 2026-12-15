-- Preserve the original image slots of imported completion reports.
DROP TRIGGER item_image_slot;
CREATE TRIGGER item_image_slot BEFORE INSERT ON item_images
WHEN NOT EXISTS (
    SELECT 1 FROM items WHERE id=NEW.item_id AND visibility='public' AND (
        (kind='message' AND position IS NULL
            AND json_extract(body,'$.source') IN ('user','agent_finished')
            AND json_extract(body,'$.content[' || NEW.content_index || '].kind')='image')
        OR (kind='tool'
            AND json_extract(tool_attachments,'$[' || NEW.content_index || '].kind')='image')
    )
) BEGIN SELECT RAISE(ABORT, 'attachment requires an original image slot'); END;
