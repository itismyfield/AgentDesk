CREATE FUNCTION adk_notify_dashboard_user() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM adk_notify_dashboard('user', NEW.id, NULL,
        CASE TG_OP WHEN 'INSERT' THEN 'created' ELSE 'updated' END, NEW.revision, NULL);
    RETURN NULL;
END;
$$;
CREATE TRIGGER adk_dashboard_user_added AFTER INSERT ON dashboard_users
FOR EACH ROW EXECUTE FUNCTION adk_notify_dashboard_user();
CREATE TRIGGER adk_dashboard_user_changed AFTER UPDATE ON dashboard_users
FOR EACH ROW WHEN (OLD.revision IS DISTINCT FROM NEW.revision)
EXECUTE FUNCTION adk_notify_dashboard_user();
