CREATE TABLE projects (
  id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, name TEXT NOT NULL,
  repo TEXT, umbrella_issue BIGINT, UNIQUE (repo, umbrella_issue),
  status TEXT NOT NULL CHECK (status IN ('planned','active','archived')),
  control TEXT NOT NULL DEFAULT 'running' CHECK (control IN ('running','stopping','stopped')),
  stop_mode TEXT CHECK (stop_mode IN ('immediate','finish')),
  control_epoch BIGINT NOT NULL DEFAULT 1,
  stage_owners JSONB NOT NULL DEFAULT '{}',
  max_active_items INT NOT NULL DEFAULT 2,
  decision_agent TEXT,
  paid_cap_usd NUMERIC(10,2),
  pipeline_revision BIGINT NOT NULL, revision BIGINT NOT NULL DEFAULT 1);

CREATE TABLE project_pipeline_revisions (
  id UUID PRIMARY KEY, project_id TEXT NOT NULL REFERENCES projects, revision BIGINT NOT NULL,
  definition JSONB NOT NULL, actor TEXT NOT NULL, reason TEXT NOT NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(), UNIQUE (project_id, revision));

CREATE TABLE project_items (
  uid UUID PRIMARY KEY, project_id TEXT NOT NULL REFERENCES projects, id TEXT NOT NULL,
  title TEXT NOT NULL, body TEXT NOT NULL DEFAULT '', acceptance JSONB NOT NULL DEFAULT '[]',
  input JSONB NOT NULL DEFAULT '{}', skip TEXT[] NOT NULL DEFAULT '{}',
  repo TEXT, issue_number BIGINT, closes_issue BOOLEAN NOT NULL DEFAULT false,
  priority TEXT CHECK (priority IN ('0','0''','1','2')), roi SMALLINT, level TEXT,
  status TEXT NOT NULL CHECK (status IN
    ('draft','waiting','ready','running','needs_decision','done','failed','cancelled')),
  status_reason JSONB, pipeline_revision_id UUID REFERENCES project_pipeline_revisions,
  pinned_spec JSONB,
  cap_usd NUMERIC(10,2),
  pending_parent JSONB,
  eval JSONB,
  released_at TIMESTAMPTZ, revision BIGINT NOT NULL DEFAULT 1,
  UNIQUE (project_id, id), UNIQUE (project_id, uid));
CREATE UNIQUE INDEX project_items_one_closer ON project_items (repo, issue_number) WHERE closes_issue;

CREATE TABLE project_item_deps (
  project_id TEXT NOT NULL, item_uid UUID NOT NULL, depends_on_uid UUID NOT NULL,
  PRIMARY KEY (item_uid, depends_on_uid), CHECK (item_uid <> depends_on_uid),
  FOREIGN KEY (project_id, item_uid) REFERENCES project_items (project_id, uid) DEFERRABLE INITIALLY DEFERRED,
  FOREIGN KEY (project_id, depends_on_uid) REFERENCES project_items (project_id, uid) DEFERRABLE INITIALLY DEFERRED);

CREATE TABLE stage_runs (
  id UUID PRIMARY KEY, item_uid UUID NOT NULL REFERENCES project_items,
  pipeline_revision_id UUID NOT NULL REFERENCES project_pipeline_revisions,
  stage_id TEXT NOT NULL, instance_key TEXT NOT NULL DEFAULT '', attempt INT NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('work','skip','limit','ask','triage')),
  target_run_id UUID REFERENCES stage_runs,
  owner TEXT NOT NULL CHECK (owner IN ('server','coord')),
  input_digest BYTEA NOT NULL, input JSONB NOT NULL,
  executor JSONB NOT NULL, control_epoch BIGINT NOT NULL,
  state TEXT NOT NULL CHECK (state IN ('reserved','consumed','started','unknown','settled')),
  node_id TEXT, evidence JSONB NOT NULL DEFAULT '{}',
  handle JSONB,
  resource TEXT, resource_held BOOLEAN NOT NULL DEFAULT false, batch_id UUID,
  estimate_usd NUMERIC(10,4), cost_usd NUMERIC(10,4),
  outcome TEXT CHECK (outcome IN ('passed','rejected','failed','errored','superseded','cancelled',
                                  'not_started','not_skipped','needs_decision','granted','stopped')),
  outputs JSONB, picked TEXT,
  accepted_by UUID REFERENCES stage_runs, revoked_at TIMESTAMPTZ,
  verdict JSONB, failures JSONB,
  check_after TIMESTAMPTZ, deadline_at TIMESTAMPTZ,
  reserved_at TIMESTAMPTZ NOT NULL DEFAULT now(), started_at TIMESTAMPTZ, settled_at TIMESTAMPTZ,
  CHECK ((state = 'settled') = (outcome IS NOT NULL)),
  CHECK ((kind = 'triage') = (target_run_id IS NOT NULL)),
  CHECK (NOT resource_held OR (resource IS NOT NULL AND state <> 'settled')),
  UNIQUE (item_uid, stage_id, instance_key, attempt));
CREATE UNIQUE INDEX stage_runs_one_open ON stage_runs (item_uid, stage_id, instance_key)
  WHERE state <> 'settled' AND kind <> 'triage';
CREATE UNIQUE INDEX stage_runs_one_open_triage ON stage_runs (item_uid, stage_id, instance_key)
  WHERE state <> 'settled' AND kind = 'triage';
CREATE UNIQUE INDEX stage_runs_one_result ON stage_runs (item_uid, stage_id, instance_key, input_digest)
  WHERE kind IN ('work','skip') AND revoked_at IS NULL
    AND (state <> 'settled' OR outcome = 'passed' OR accepted_by IS NOT NULL);
CREATE INDEX stage_runs_held ON stage_runs (resource) WHERE resource_held;

CREATE TABLE project_events (
  seq BIGSERIAL PRIMARY KEY, project_id TEXT NOT NULL, item_uid UUID, run_id UUID,
  kind TEXT NOT NULL, actor TEXT NOT NULL, payload JSONB NOT NULL, created_at TIMESTAMPTZ NOT NULL DEFAULT now());
CREATE TABLE artifacts (hash TEXT PRIMARY KEY, node_id TEXT NOT NULL, bytes BIGINT NOT NULL,
  media_type TEXT NOT NULL, name TEXT NOT NULL, created_at TIMESTAMPTZ NOT NULL DEFAULT now());
ALTER TABLE decision_requests ADD COLUMN stage_run_id UUID REFERENCES stage_runs;
CREATE UNIQUE INDEX decision_requests_stage_run ON decision_requests (stage_run_id) WHERE stage_run_id IS NOT NULL;

CREATE FUNCTION adk_notify_project_engine() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  PERFORM pg_notify('adk_project_engine', '');
  RETURN NULL;
END;
$$;
CREATE TRIGGER adk_project_event_wakeup AFTER INSERT ON project_events
FOR EACH ROW EXECUTE FUNCTION adk_notify_project_engine();

CREATE OR REPLACE FUNCTION adk_notify_decision_selected() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  PERFORM pg_notify('adk_routine_due', '');
  PERFORM pg_notify('adk_project_engine', '');
  RETURN NULL;
END;
$$;

CREATE OR REPLACE FUNCTION adk_notify_delegation_result() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  PERFORM pg_notify('adk_delegation_result', '');
  PERFORM pg_notify('adk_project_engine', '');
  RETURN NULL;
END;
$$;
