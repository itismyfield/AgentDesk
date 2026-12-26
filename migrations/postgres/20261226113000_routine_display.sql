ALTER TABLE routines
    ADD COLUMN display_name TEXT,
    ADD COLUMN description TEXT,
    ADD COLUMN is_test BOOLEAN NOT NULL DEFAULT FALSE;
