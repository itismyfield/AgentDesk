ALTER TABLE audit_logs ADD COLUMN discord_event_key TEXT UNIQUE;

CREATE TABLE discord_audit_pending (
    event_key TEXT PRIMARY KEY,
    entity_type TEXT NOT NULL,
    entity_id TEXT NOT NULL,
    action TEXT NOT NULL CHECK (action IN ('inject', 'reset')),
    actor TEXT NOT NULL,
    detail JSONB NOT NULL,
    recorded_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_discord_audit_pending_recorded_at
    ON discord_audit_pending (recorded_at, event_key);
