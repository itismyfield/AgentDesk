-- The retired execution a session row held before a successor, a legacy return or the row's deletion
-- took it, kept so that its end can still be proven where it ran.
CREATE TABLE superseded_hosted_executions (
    session_id BIGINT NOT NULL,
    execution_nonce TEXT NOT NULL,
    hosted_execution JSONB NOT NULL,
    superseded_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (execution_nonce, session_id)
);

CREATE FUNCTION agentdesk_keep_superseded_hosted_execution()
RETURNS TRIGGER LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO superseded_hosted_executions (session_id, execution_nonce, hosted_execution)
    VALUES (OLD.id, OLD.hosted_execution ->> 'execution_nonce', OLD.hosted_execution)
    ON CONFLICT DO NOTHING;
    RETURN NULL;
END
$$;

CREATE TRIGGER trg_keep_superseded_hosted_execution
    AFTER UPDATE OF hosted_execution ON sessions FOR EACH ROW
    WHEN ((OLD.hosted_execution ->> 'state') = 'retired'
        AND (OLD.hosted_execution ->> 'execution_nonce') IS NOT NULL
        AND (NEW.hosted_execution ->> 'execution_nonce')
            IS DISTINCT FROM (OLD.hosted_execution ->> 'execution_nonce'))
    EXECUTE FUNCTION agentdesk_keep_superseded_hosted_execution();

CREATE TRIGGER trg_keep_deleted_hosted_execution
    AFTER DELETE ON sessions FOR EACH ROW
    WHEN ((OLD.hosted_execution ->> 'state') = 'retired'
        AND (OLD.hosted_execution ->> 'execution_nonce') IS NOT NULL)
    EXECUTE FUNCTION agentdesk_keep_superseded_hosted_execution();
