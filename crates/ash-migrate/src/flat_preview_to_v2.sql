ALTER TABLE items ADD COLUMN tool_receipt TEXT CHECK (
    tool_receipt IS NULL OR (
        kind='tool' AND visibility='public' AND position IS NOT NULL AND json_valid(tool_receipt)
    )
);
