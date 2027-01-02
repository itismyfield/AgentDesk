ALTER TABLE projects
    ADD COLUMN owner_channel_id TEXT,
    ADD COLUMN owner_parent_id TEXT,
    ADD CONSTRAINT project_owner_thread CHECK (owner_parent_id IS NULL OR owner_channel_id IS NOT NULL);
