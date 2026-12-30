ALTER TABLE decision_requests
    ADD COLUMN scope TEXT NOT NULL DEFAULT 'forum'
    CHECK (scope IN ('both', 'forum') OR (scope = 'dm' AND recipient_user_id IS NOT NULL));

ALTER TABLE decision_publications
    DROP CONSTRAINT decision_publications_pkey,
    DROP CONSTRAINT decision_publications_check,
    ALTER COLUMN forum_id DROP NOT NULL,
    ADD COLUMN place TEXT NOT NULL DEFAULT 'forum',
    ADD COLUMN dm_channel_id TEXT,
    ADD COLUMN dm_message_id TEXT,
    ADD COLUMN deleted_at TIMESTAMPTZ,
    ADD PRIMARY KEY (request_id, place),
    ADD UNIQUE (dm_channel_id, dm_message_id),
    ADD CHECK (
      (place = 'forum' AND forum_id IS NOT NULL AND dm_channel_id IS NULL AND dm_message_id IS NULL)
      OR (place = 'dm' AND forum_id IS NULL AND forum_thread_id IS NULL AND forum_message_id IS NULL
          AND (dm_channel_id IS NOT NULL OR state = 'post_failed'))
    ),
    ADD CHECK (
      (state = 'disabled' AND error IS NULL AND
         ((forum_thread_id IS NOT NULL AND forum_message_id IS NOT NULL) OR dm_message_id IS NOT NULL))
      OR (deleted_at IS NULL AND forum_thread_id IS NULL AND forum_message_id IS NULL AND dm_message_id IS NULL
          AND ((state = 'posting' AND error IS NULL) OR (state = 'post_failed' AND error IS NOT NULL)))
    );

UPDATE decision_publications p SET deleted_at = r.forum_deleted_at
FROM decision_requests r WHERE p.request_id = r.request_id AND r.forum_deleted_at IS NOT NULL AND p.state = 'disabled';

ALTER TABLE decision_followups
    DROP CONSTRAINT decision_followups_request_id_kind_idempotency_key_key,
    ADD COLUMN place TEXT NOT NULL DEFAULT 'forum' CHECK (place IN ('forum','dm')),
    ADD UNIQUE (request_id, kind, idempotency_key, place);

CREATE VIEW decision_publication_status AS
SELECT r.request_id,
       CASE WHEN (f.state = 'disabled' AND f.deleted_at IS NULL)
              OR (d.state = 'disabled' AND d.deleted_at IS NULL) THEN 'disabled'
            WHEN f.state = 'posting' OR d.state = 'posting' THEN 'posting'
            WHEN (r.scope <> 'dm' AND f.request_id IS NULL) OR (r.scope <> 'forum' AND d.request_id IS NULL)
              THEN 'pending' ELSE 'post_failed' END AS state,
       CASE WHEN d.state = 'disabled' AND d.deleted_at IS NULL
              AND (f.state IS DISTINCT FROM 'disabled' OR f.deleted_at IS NOT NULL) THEN 'dm'
            WHEN r.scope = 'dm' OR f.request_id IS NULL AND d.request_id IS NOT NULL THEN 'dm'
            ELSE 'forum' END AS preferred,
       f.forum_id,
       CASE WHEN f.deleted_at IS NULL THEN f.forum_thread_id END AS forum_thread_id,
       CASE WHEN f.deleted_at IS NULL THEN f.forum_message_id END AS forum_message_id,
       CASE WHEN r.scope <> 'dm' THEN CASE WHEN f.deleted_at IS NOT NULL THEN 'deleted'
            ELSE COALESCE(f.state, 'pending') END END AS forum_state,
       CASE WHEN r.scope <> 'forum' THEN CASE WHEN d.deleted_at IS NOT NULL THEN 'deleted'
            ELSE COALESCE(d.state, 'pending') END END AS dm_state,
       f.error AS forum_error, d.error AS dm_error,
       COALESCE(f.error, d.error) AS error
FROM decision_requests r
LEFT JOIN decision_publications f ON f.request_id = r.request_id AND f.place = 'forum'
LEFT JOIN decision_publications d ON d.request_id = r.request_id AND d.place = 'dm';

CREATE OR REPLACE FUNCTION adk_notify_decision() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE changed UUID;
BEGIN
    IF TG_TABLE_NAME = 'decision_delivery_attempts' THEN
        SELECT e.request_id INTO changed FROM decision_input_events e WHERE e.event_id = NEW.event_id;
    ELSE
        changed := NEW.request_id;
    END IF;
    IF changed IS NOT NULL THEN
        PERFORM adk_notify_dashboard('decision', CASE WHEN EXISTS (
            SELECT 1 FROM decision_requests WHERE request_id = changed AND scope = 'dm'
        ) THEN 'private' ELSE changed::TEXT END, NULL,
            CASE WHEN TG_TABLE_NAME = 'decision_requests' AND TG_OP = 'INSERT'
                 THEN 'created' ELSE 'updated' END, NULL, NULL);
    END IF;
    RETURN NULL;
END;
$$;

CREATE TRIGGER adk_decision_removed AFTER UPDATE OF deleted_at ON decision_publications
FOR EACH ROW WHEN (OLD.deleted_at IS DISTINCT FROM NEW.deleted_at)
EXECUTE FUNCTION adk_notify_decision();
