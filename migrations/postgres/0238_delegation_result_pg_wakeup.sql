CREATE FUNCTION adk_notify_delegation_result() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_notify('adk_delegation_result', '');
    RETURN NULL;
END;
$$;

CREATE TRIGGER adk_delegation_result_wakeup
AFTER INSERT OR UPDATE OF terminal_outcome, terminal_confirmed_at, consumed_origin_ids ON turns
FOR EACH ROW WHEN (NEW.terminal_outcome IS NOT NULL AND NEW.terminal_confirmed_at IS NOT NULL
    AND cardinality(NEW.consumed_origin_ids) > 0)
EXECUTE FUNCTION adk_notify_delegation_result();
