use serde_json::Value;
use sqlx::PgPool;

use super::CampaignError;

// Match the dashboard's currentLedgerStageSegment and isLedgerHumanApprovalPending.
const APPROVAL_PATTERN: &str = "(착지|머지|배포|사용자|결정 *포럼) *승인 *대기|\
    awaiting +(landing|human|user) +approval";
const JS_WHITESPACE: &str = " \t\n\r\u{b}\u{c}\u{a0}\u{1680}\u{2000}\u{2001}\u{2002}\u{2003}\
    \u{2004}\u{2005}\u{2006}\u{2007}\u{2008}\u{2009}\u{200a}\u{2028}\u{2029}\u{202f}\
    \u{205f}\u{3000}\u{feff}";

const DIGEST_SQL: &str = concat!(
    "WITH page AS MATERIALIZED (",
    campaign_page_sql!("id, revision, updated_at, document"),
    r#")
        SELECT jsonb_build_object(
            'id', id,
            'title', document->'title',
            'status', document->'status',
            'round', document->'round',
            'revision', revision,
            'auto_queue', COALESCE(document->'auto_queue', 'false'::jsonb),
            'updated_at', document->'updated_at',
            'nodes_partial', true,
            'node_total', digest.node_total,
            'node_counts', digest.node_counts,
            'pending_approvals', digest.pending_approvals,
            'running_nodes', digest.running_nodes,
            'running_ledger', digest.running_ledger
        )
        FROM page
        CROSS JOIN LATERAL (
            SELECT count(*) AS node_total,
                   jsonb_build_object(
                       'pending',   count(*) FILTER (WHERE node->>'status' = 'pending'),
                       'running',   count(*) FILTER (WHERE node->>'status' = 'running'),
                       'blocked',   count(*) FILTER (WHERE node->>'status' = 'blocked'),
                       'completed', count(*) FILTER (WHERE node->>'status' = 'completed'),
                       'failed',    count(*) FILTER (WHERE node->>'status' = 'failed'),
                       'skipped',   count(*) FILTER (WHERE node->>'status' = 'skipped')
                   ) AS node_counts,
                   COALESCE(
                       jsonb_agg(jsonb_build_object(
                           'id', node->'id',
                           'title', node->'title',
                           'assignee', node->'assignee',
                           'issue_url', node->'issue_url',
                           'updated_at', node->'updated_at'
                       ) ORDER BY ordinal) FILTER (
                           WHERE document->>'status' NOT IN ('completed', 'cancelled')
                             AND node->>'status' NOT IN ('completed', 'skipped')
                             AND node->>'id' <> ''
                             AND EXISTS (
                                 SELECT 1
                                 FROM (VALUES (node->>'stage'), (node->>'next_action'),
                                              (node->>'blocker')) AS fields(field)
                                 WHERE (
                                     SELECT segment
                                     FROM regexp_split_to_table(
                                         translate(field, $4, repeat(' ', char_length($4))),
                                         '→|->'
                                     ) WITH ORDINALITY AS segments(segment, position)
                                     WHERE btrim(segment) <> ''
                                     ORDER BY position DESC
                                     LIMIT 1
                                 ) COLLATE "C" ~* $3
                             )
                       ),
                       '[]'::jsonb
                   ) AS pending_approvals,
                   COALESCE(
                       jsonb_agg(jsonb_build_object(
                           'id', node->'id',
                           'title', node->'title',
                           'stage', node->'stage',
                           'assignee', node->'assignee',
                           'issue_url', node->'issue_url'
                       ) ORDER BY ordinal) FILTER (
                           WHERE document->>'status' = 'active' AND node->>'status' = 'running'
                       ),
                       '[]'::jsonb
                   ) AS running_nodes,
                   COALESCE(
                       jsonb_object_agg(node->>'id', jsonb_build_object(
                           'phase', node->'phase', 'attempts', node->'attempts'
                       )) FILTER (
                           WHERE document->>'status' = 'active' AND node->>'status' = 'running'
                             AND node->>'id' IS NOT NULL
                             AND (node->>'phase' IS NOT NULL OR node->>'attempts' IS NOT NULL)
                       ),
                       '{}'::jsonb
                   ) AS running_ledger
            FROM jsonb_array_elements(document->'nodes') WITH ORDINALITY AS nodes(node, ordinal)
        ) AS digest
        "#,
    campaign_page_sql!(@order),
);

pub async fn list_digest(
    pool: &PgPool,
    limit: i64,
    offset: i64,
) -> Result<Vec<Value>, CampaignError> {
    Ok(sqlx::query_scalar(DIGEST_SQL)
        .bind(limit)
        .bind(offset)
        .bind(APPROVAL_PATTERN)
        .bind(JS_WHITESPACE)
        .fetch_all(pool)
        .await?)
}
