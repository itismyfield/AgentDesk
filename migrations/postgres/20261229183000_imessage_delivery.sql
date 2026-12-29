DROP INDEX imsg_one_unresolved_external_send;
CREATE UNIQUE INDEX imsg_one_unresolved_external_send ON imsg_reply_actions(origin_id)
WHERE purpose IN ('progress','final','fallback','expiry') AND status IN ('claimed','unknown')
  AND NOT (purpose='progress' AND action_key='channel');
CREATE UNIQUE INDEX imsg_channel_answer ON imsg_reply_actions(origin_id)
WHERE purpose IN ('final','fallback') AND action_key='channel';
