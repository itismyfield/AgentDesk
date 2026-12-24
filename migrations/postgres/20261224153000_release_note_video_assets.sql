ALTER TABLE release_note_assets
    DROP CONSTRAINT release_note_assets_mime_check,
    DROP CONSTRAINT release_note_assets_content_check,
    ADD CONSTRAINT release_note_assets_media_check CHECK (
        (mime IN ('image/png', 'image/jpeg', 'image/webp')
            AND octet_length(content) BETWEEN 1 AND 2097152)
        OR (mime IN ('video/mp4', 'video/webm')
            AND octet_length(content) BETWEEN 1 AND 16777216)
    );
