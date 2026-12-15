-- Preserve the original v47 failure privately. The public summary still uses
-- its sanitized terminal phase and never exposes provider or host error text.
ALTER TABLE items ADD COLUMN imported_summary_failure TEXT CHECK (
    imported_summary_failure IS NULL OR (
        kind='summary' AND visibility='public' AND position IS NOT NULL
        AND json_extract(body,'$.phase') IS 'failed'
    )
);
