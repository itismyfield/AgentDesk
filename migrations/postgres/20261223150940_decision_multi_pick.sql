ALTER TABLE decision_requests ADD COLUMN multiple BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE decision_publications ADD COLUMN draft SMALLINT[] NOT NULL DEFAULT '{}';
ALTER TABLE decision_options
    ADD COLUMN recommended BOOLEAN NOT NULL DEFAULT FALSE,
    DROP CONSTRAINT decision_options_ordinal_check,
    ADD CONSTRAINT decision_options_ordinal_check CHECK (ordinal BETWEEN 1 AND 25);
ALTER TABLE decision_input_events ALTER COLUMN option_ordinal TYPE SMALLINT[]
    USING CASE WHEN option_ordinal IS NOT NULL THEN ARRAY[option_ordinal] END;
ALTER TABLE decision_input_events RENAME COLUMN option_ordinal TO option_ordinals;
