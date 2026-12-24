ALTER TABLE google_calendar_events
    DROP CONSTRAINT google_calendar_events_check,
    ADD CONSTRAINT google_calendar_events_check CHECK (
        (starts_at IS NOT NULL AND ends_at >= starts_at AND ends_at IS NOT NULL
            AND start_date IS NULL AND end_date IS NULL)
        OR
        (start_date IS NOT NULL AND end_date > start_date AND end_date IS NOT NULL
            AND starts_at IS NULL AND ends_at IS NULL)
    );
