ALTER TABLE campaigns ADD CONSTRAINT campaigns_node_plans CHECK (
    NOT jsonb_path_exists(document, '$.nodes[*] ? (
        !exists(@.wait) || !exists(@.due_at) || !exists(@.checks) ||
        (exists(@.auto_closed_from) && !exists(@.auto_closed_from.due_at))
    )')
) NOT VALID;
