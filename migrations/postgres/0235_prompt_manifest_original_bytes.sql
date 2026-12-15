UPDATE prompt_manifest_layers
SET original_bytes = COALESCE(OCTET_LENGTH(full_content), OCTET_LENGTH(redacted_preview), chars)
WHERE original_bytes IS NULL;

ALTER TABLE prompt_manifest_layers ALTER COLUMN original_bytes SET NOT NULL;
