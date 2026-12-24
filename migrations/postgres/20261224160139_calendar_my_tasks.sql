CREATE TABLE calendar_manual_entries (
    id BIGSERIAL PRIMARY KEY,
    title TEXT NOT NULL CHECK (btrim(title) <> ''),
    description TEXT NOT NULL DEFAULT '',
    all_day BOOLEAN NOT NULL,
    starts_at TIMESTAMPTZ,
    ends_at TIMESTAMPTZ,
    start_date DATE,
    end_date DATE,
    time_zone TEXT,
    workspace_id TEXT,
    project_id TEXT,
    url TEXT,
    revision BIGINT NOT NULL DEFAULT 1,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    deleted_at TIMESTAMPTZ,
    actor JSONB NOT NULL,
    creator_kind TEXT NOT NULL,
    creator_id TEXT NOT NULL,
    idempotency_key TEXT NOT NULL CHECK (idempotency_key <> ''),
    create_digest TEXT NOT NULL,
    UNIQUE (creator_kind, creator_id, idempotency_key),
    CHECK (
        (all_day AND starts_at IS NULL AND ends_at IS NULL AND
         start_date IS NOT NULL AND end_date IS NOT NULL AND start_date < end_date)
        OR
        (NOT all_day AND start_date IS NULL AND end_date IS NULL AND
         starts_at IS NOT NULL AND ends_at IS NOT NULL AND starts_at < ends_at)
    )
);

CREATE INDEX calendar_manual_range ON calendar_manual_entries (starts_at, id) WHERE NOT all_day AND deleted_at IS NULL;
CREATE INDEX calendar_manual_day_range ON calendar_manual_entries (start_date, id) WHERE all_day AND deleted_at IS NULL;

CREATE FUNCTION adk_calendar_release_note_notify() RETURNS TRIGGER LANGUAGE plpgsql AS $$
BEGIN
    PERFORM adk_notify_dashboard('calendar', 'release_note:' || NEW.id::TEXT, NULL,
        CASE WHEN TG_OP = 'INSERT' THEN 'created' ELSE 'updated' END, NULL, NULL);
    RETURN NULL;
END;
$$;
CREATE TRIGGER calendar_release_note_insert AFTER INSERT ON release_notes
FOR EACH ROW EXECUTE FUNCTION adk_calendar_release_note_notify();
CREATE TRIGGER calendar_release_note_update AFTER UPDATE ON release_notes
FOR EACH ROW WHEN (
    OLD.title IS DISTINCT FROM NEW.title OR
    OLD.messages IS DISTINCT FROM NEW.messages OR
    OLD.data_model IS DISTINCT FROM NEW.data_model OR
    OLD.period_end IS DISTINCT FROM NEW.period_end
) EXECUTE FUNCTION adk_calendar_release_note_notify();

CREATE TABLE google_calendar_sync (
    actor JSONB NOT NULL DEFAULT '{"kind":"system","id":"google_calendar_sync","verified":true}'::JSONB,
    owner_id TEXT NOT NULL,
    calendar_id TEXT NOT NULL,
    sync_token TEXT,
    checked_at TIMESTAMPTZ NOT NULL,
    synced_at TIMESTAMPTZ,
    error_reason TEXT,
    lease_id UUID,
    lease_until TIMESTAMPTZ,
    PRIMARY KEY (owner_id, calendar_id),
    CHECK ((lease_id IS NULL) = (lease_until IS NULL))
);

CREATE TABLE google_calendar_events (
    actor JSONB NOT NULL DEFAULT '{"kind":"system","id":"google_calendar_sync","verified":true}'::JSONB,
    owner_id TEXT NOT NULL,
    calendar_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    title TEXT NOT NULL,
    description TEXT NOT NULL,
    starts_at TIMESTAMPTZ,
    ends_at TIMESTAMPTZ,
    start_date DATE,
    end_date DATE,
    time_zone TEXT,
    url TEXT,
    updated_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (owner_id, calendar_id, event_id),
    FOREIGN KEY (owner_id, calendar_id) REFERENCES google_calendar_sync(owner_id, calendar_id) ON DELETE CASCADE,
    CHECK (
        (starts_at IS NOT NULL AND ends_at > starts_at AND ends_at IS NOT NULL
            AND start_date IS NULL AND end_date IS NULL)
        OR
        (start_date IS NOT NULL AND end_date > start_date AND end_date IS NOT NULL
            AND starts_at IS NULL AND ends_at IS NULL)
    )
);

CREATE INDEX google_calendar_timed_range ON google_calendar_events (owner_id, calendar_id, starts_at);
CREATE INDEX google_calendar_all_day_range ON google_calendar_events (owner_id, calendar_id, start_date);

CREATE TABLE my_task_lists (
    owner_id TEXT NOT NULL,
    id TEXT NOT NULL,
    name TEXT NOT NULL,
    PRIMARY KEY (owner_id, id)
);

CREATE TABLE my_tasks (
    owner_id TEXT NOT NULL,
    id UUID NOT NULL,
    fields JSONB NOT NULL,
    device JSONB,
    completed_at TIMESTAMPTZ,
    revision BIGINT NOT NULL DEFAULT 1,
    sync_state TEXT NOT NULL CHECK (sync_state IN ('synced', 'pending', 'failed')),
    sync_error TEXT,
    deleted BOOLEAN NOT NULL DEFAULT FALSE,
    actor JSONB NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (owner_id, id)
);

CREATE UNIQUE INDEX my_tasks_device ON my_tasks(owner_id, (device ->> 'id')) WHERE device IS NOT NULL;
CREATE INDEX my_tasks_page ON my_tasks(owner_id, id) WHERE NOT deleted;

CREATE TABLE my_task_commands (
    owner_id TEXT NOT NULL,
    id UUID NOT NULL,
    task_id UUID NOT NULL,
    op TEXT NOT NULL CHECK (op IN ('create', 'update', 'delete')),
    idempotency_key TEXT,
    desired JSONB NOT NULL,
    baseline JSONB,
    status TEXT NOT NULL DEFAULT 'queued' CHECK (status IN ('queued', 'executing', 'done', 'failed')),
    actor JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (owner_id, id),
    UNIQUE (owner_id, idempotency_key),
    FOREIGN KEY (owner_id, task_id) REFERENCES my_tasks(owner_id, id)
);

CREATE UNIQUE INDEX my_tasks_one_pending ON my_task_commands(owner_id, task_id) WHERE status IN ('queued','executing');
CREATE INDEX my_tasks_pending ON my_task_commands(owner_id, created_at, id) WHERE status IN ('queued','executing');

CREATE TABLE my_task_sync (
    owner_id TEXT PRIMARY KEY,
    available BOOLEAN NOT NULL DEFAULT TRUE,
    as_of TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE FUNCTION adk_personal_row_notice() RETURNS TRIGGER LANGUAGE plpgsql AS $$
DECLARE
    prev JSONB := to_jsonb(OLD);
    curr JSONB := to_jsonb(NEW);
    item JSONB := COALESCE(curr, prev);
    ignored TEXT[] := ARRAY['actor','updated_at','device'];
    op TEXT;
BEGIN
    IF TG_OP = 'UPDATE' AND (curr - ignored) = (prev - ignored) THEN RETURN NULL; END IF;
    op := CASE WHEN TG_OP='DELETE' OR item->>'deleted'='true' OR item->>'deleted_at' IS NOT NULL THEN 'deleted'
               WHEN TG_OP='INSERT' THEN 'created' ELSE 'updated' END;
    PERFORM adk_notify_dashboard(TG_ARGV[0], TG_ARGV[1] || (item->>'id'),
        item->>'project_id', op, (item->>'revision')::BIGINT, NULL);
    RETURN NULL;
END;
$$;

CREATE TRIGGER calendar_manual_notice AFTER INSERT OR UPDATE OR DELETE ON calendar_manual_entries
FOR EACH ROW EXECUTE FUNCTION adk_personal_row_notice('calendar','manual:');
CREATE TRIGGER my_task_row_notice AFTER INSERT OR UPDATE OR DELETE ON my_tasks
FOR EACH ROW EXECUTE FUNCTION adk_personal_row_notice('my_task','');

CREATE FUNCTION adk_google_snapshot_notice() RETURNS TRIGGER LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP='UPDATE' THEN
        IF NOT EXISTS (TABLE touched EXCEPT TABLE prior) THEN RETURN NULL; END IF;
    ELSIF NOT EXISTS (SELECT 1 FROM touched) THEN RETURN NULL;
    END IF;
    PERFORM adk_notify_dashboard('calendar','google',NULL,'updated',NULL,NULL);
    RETURN NULL;
END;
$$;

CREATE TRIGGER google_event_insert AFTER INSERT ON google_calendar_events
REFERENCING NEW TABLE AS touched FOR EACH STATEMENT EXECUTE FUNCTION adk_google_snapshot_notice();
CREATE TRIGGER google_event_update AFTER UPDATE ON google_calendar_events
REFERENCING NEW TABLE AS touched OLD TABLE AS prior FOR EACH STATEMENT EXECUTE FUNCTION adk_google_snapshot_notice();
CREATE TRIGGER google_event_delete AFTER DELETE ON google_calendar_events
REFERENCING OLD TABLE AS touched FOR EACH STATEMENT EXECUTE FUNCTION adk_google_snapshot_notice();

CREATE FUNCTION adk_reminders_source_notice() RETURNS TRIGGER LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP='UPDATE' AND to_jsonb(OLD) - 'as_of' = to_jsonb(NEW) - 'as_of' THEN RETURN NULL; END IF;
    PERFORM adk_notify_dashboard('my_task','reminders',NULL,'updated',NULL,NULL);
    RETURN NULL;
END;
$$;

CREATE TRIGGER my_task_list_notice AFTER INSERT OR UPDATE OR DELETE ON my_task_lists
FOR EACH ROW EXECUTE FUNCTION adk_reminders_source_notice();
CREATE TRIGGER my_task_source_notice AFTER INSERT OR UPDATE OF available OR DELETE ON my_task_sync
FOR EACH ROW EXECUTE FUNCTION adk_reminders_source_notice();
