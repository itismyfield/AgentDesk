//! Admission policy reads go through the production router, including its owner and O fences.
use super::pg_tests::{ctx_for_channel, seed_agent_with_preference};
use super::*;
use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::db::pg_wire_proxy::PgWireProxy;
use serde_json::json;

fn policy_reads(proxy: &PgWireProxy) -> Vec<String> {
    proxy
        .executions()
        .into_iter()
        .filter(|sql| {
            let sql = sql.to_ascii_lowercase();
            sql.contains("from agents")
                && (sql.contains("execution_requirements")
                    || sql.contains("default_execution_node_id"))
        })
        .collect()
}

fn dependency_failure(decision: IntakeRouterDecision) -> String {
    match decision {
        IntakeRouterDecision::Blocked {
            reason: IntakeBlockedReason::RoutingDependencyFailed { detail },
        } => detail,
        other => panic!("expected policy dependency block, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn admission_policy_preserves_mode_parse_and_missing_defaults_pg() {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let channel = "policy-mode-and-parse";
    let disabled = ctx_for_channel(IntakeRoutingMode::Disabled, channel);
    let hook_disabled = IntakeRouterDecision::RanLocal {
        reason: RanLocalReason::HookDisabled,
    };
    assert_eq!(try_route_intake(&pool, &disabled).await, hook_disabled);
    seed_agent_with_preference(&pool, "mode-agent", channel, json!([])).await;
    assert_eq!(try_route_intake(&pool, &disabled).await, hook_disabled);

    for mode in [IntakeRoutingMode::Disabled, IntakeRoutingMode::Observe] {
        let ctx = ctx_for_channel(mode, channel);
        sqlx::query(
            "UPDATE agents SET default_execution_node_id='policy-default' WHERE id='mode-agent'",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            dependency_failure(try_route_intake(&pool, &ctx).await),
            "agent default execution node requires enforce routing"
        );
        sqlx::query("UPDATE agents SET execution_requirements=$1 WHERE id='mode-agent'")
            .bind(json!({"os":["windows"]}))
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            dependency_failure(try_route_intake(&pool, &ctx).await),
            "hard execution requirements require enforce routing"
        );
        sqlx::query("UPDATE agents SET execution_requirements='{}'::jsonb WHERE id='mode-agent'")
            .execute(&pool)
            .await
            .unwrap();
    }
    sqlx::query("UPDATE agents SET execution_requirements=$1 WHERE id='mode-agent'")
        .bind(json!({"os":"windows"}))
        .execute(&pool)
        .await
        .unwrap();
    let ctx = ctx_for_channel(IntakeRoutingMode::Enforce, channel);
    assert!(
        dependency_failure(try_route_intake(&pool, &ctx).await)
            .starts_with("execution policy lookup failed:")
    );
    pool.close().await;
    fixture.drop().await;
}
