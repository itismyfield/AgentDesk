ALTER TABLE decision_publications ADD COLUMN display JSONB;
CREATE INDEX project_events_decision_display ON project_events (actor, (payload->>'request'), seq DESC)
  WHERE kind IN ('rule_answer','goal_asked');
