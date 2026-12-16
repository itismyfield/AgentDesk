WITH slots(legacy, canonical) AS (
    VALUES ('onboarding_command_provider_2', 'onboarding_provider_provider_2'),
           ('onboarding_command_token_2', 'onboarding_provider_token_2')
)
UPDATE kv_meta AS saved SET key = slots.canonical
FROM slots
WHERE saved.key = slots.legacy
  AND NOT EXISTS (SELECT 1 FROM kv_meta AS existing WHERE existing.key = slots.canonical);
