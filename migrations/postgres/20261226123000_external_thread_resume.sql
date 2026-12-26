ALTER TABLE external_threads
    ADD COLUMN bind_state TEXT CHECK (bind_state IN ('registered', 'managed', 'released')),
    ADD COLUMN release_requested BOOLEAN NOT NULL DEFAULT FALSE;
