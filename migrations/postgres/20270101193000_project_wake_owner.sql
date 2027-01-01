ALTER TABLE projects ADD COLUMN wake_owner BOOLEAN NOT NULL DEFAULT false;
ALTER TABLE sessions ADD COLUMN last_progress_at TIMESTAMPTZ;
INSERT INTO project_events (project_id, kind, actor, payload)
SELECT id, 'notices_started', 'migration', '{}' FROM projects;
