CREATE INDEX project_events_judged ON project_events ((payload->>'judge'), seq DESC)
  WHERE kind = 'judge_evaluated';
