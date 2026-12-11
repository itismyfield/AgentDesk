ALTER TABLE IF EXISTS routines
    ALTER COLUMN script_ref DROP NOT NULL;

ALTER TABLE IF EXISTS routines
    ADD CONSTRAINT routines_script_ref_runner_check
        CHECK ((script_ref IS NOT NULL OR runner ->> 'kind' = 'command') IS TRUE);
