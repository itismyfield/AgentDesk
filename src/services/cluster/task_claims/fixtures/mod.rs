use serde_json::Value;
use sqlx::PgPool;

pub async fn seed_worker_node(
    pool: &PgPool,
    instance_id: &str,
    label: &str,
    heartbeat_age_secs: i64,
) {
    sqlx::query(
        "INSERT INTO worker_nodes (
                instance_id, hostname, role, effective_role, status, labels, capabilities,
                last_heartbeat_at, started_at, updated_at
             )
             VALUES (
                $1, $2, 'worker', 'worker', 'online',
                jsonb_build_array($3::TEXT), '{\"providers\":[\"codex\"]}'::jsonb,
                NOW() - ($4::BIGINT * INTERVAL '1 second'), NOW(), NOW()
             )",
    )
    .bind(instance_id)
    .bind(label)
    .bind(label)
    .bind(heartbeat_age_secs)
    .execute(pool)
    .await
    .unwrap(); // agentdesk-audit: allow-unwrap — PG test fixture; a broken step must fail the test
}

pub async fn seed_agent_and_card(pool: &PgPool) {
    sqlx::query("INSERT INTO agents (id, name) VALUES ('agent-1', 'Agent 1')")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO kanban_cards (id, title) VALUES ('card-1', 'Card 1')")
        .execute(pool)
        .await
        .unwrap();
}

pub async fn seed_dispatch_with_required_capabilities(
    pool: &PgPool,
    dispatch_id: &str,
    title: &str,
    required_capabilities: Value,
    status: &str,
) {
    sqlx::query(
        "INSERT INTO task_dispatches (
                id, kanban_card_id, to_agent_id, dispatch_type, status, title,
                required_capabilities, created_at, updated_at
             )
             VALUES ($1, 'card-1', 'agent-1', 'implementation', $2, $3, $4, NOW(), NOW())",
    )
    .bind(dispatch_id)
    .bind(status)
    .bind(title)
    .bind(required_capabilities)
    .execute(pool)
    .await
    .unwrap();
    if status == "dispatched" {
        sqlx::query(
            "UPDATE task_dispatches
                    SET claim_owner = 'mac-mini-release',
                        claimed_at = NOW(),
                        claim_expires_at = NOW() + INTERVAL '10 minutes'
                  WHERE id = $1",
        )
        .bind(dispatch_id)
        .execute(pool)
        .await
        .unwrap();
    }
}
