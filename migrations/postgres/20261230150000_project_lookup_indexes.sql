CREATE INDEX project_events_kind ON project_events (project_id, kind, seq);
CREATE INDEX project_item_deps_followers ON project_item_deps (depends_on_uid);
CREATE INDEX project_items_eval_batch ON project_items ((eval->>'batch')) WHERE eval IS NOT NULL;
