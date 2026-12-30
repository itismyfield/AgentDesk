ALTER TABLE remote_agent_requests ADD COLUMN grok_agent TEXT;

CREATE UNIQUE INDEX remote_agent_active_grok ON remote_agent_requests
    (home_node, mailbox, COALESCE(grok_agent, '뉴스견'))
    WHERE service = 'grokbot' AND (grok_agent IS NOT NULL OR caller_agent_id IS NOT NULL)
      AND wake_started_at IS NOT NULL AND settled_at IS NULL;

ALTER TABLE remote_agent_delivery_batches
    ADD COLUMN publication_scope TEXT NOT NULL DEFAULT 'dot',
    DROP CONSTRAINT remote_agent_delivery_batches_publication_id_key;

CREATE UNIQUE INDEX remote_agent_publication_scope
    ON remote_agent_delivery_batches (publication_scope, publication_id);
