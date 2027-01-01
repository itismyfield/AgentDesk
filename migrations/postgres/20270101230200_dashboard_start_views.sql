ALTER TABLE dashboard_users ADD COLUMN home_start_views SMALLINT NOT NULL DEFAULT 0 CHECK (home_start_views BETWEEN 0 AND 2);
