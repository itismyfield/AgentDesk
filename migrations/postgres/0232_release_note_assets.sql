CREATE TABLE release_note_assets (
    name TEXT PRIMARY KEY,
    period_end DATE NOT NULL,
    mime TEXT NOT NULL CHECK (mime IN ('image/png', 'image/jpeg', 'image/webp')),
    content BYTEA NOT NULL CHECK (octet_length(content) BETWEEN 1 AND 2097152)
);

CREATE INDEX release_note_assets_period_end_idx ON release_note_assets (period_end);
