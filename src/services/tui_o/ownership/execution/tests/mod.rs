use super::*;
#[cfg(test)]
use crate::db::auto_queue::test_support::TestPostgresDb;
#[cfg(test)]
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::cluster::intake_router_hook::owner_record::{custody, output};
#[cfg(test)]
use crate::services::tui_o::{cutover, ownership::GatewayOwnership};

pub async fn admission(pool: &PgPool, provider: &str, channel: u64, target: &str) -> i64 {
    sqlx::query("INSERT INTO agents(id,name,provider) VALUES('custody-agent','owner fixture',$1) ON CONFLICT(id) DO NOTHING")
        .bind(provider).execute(pool).await.unwrap();
    let mut payload = output::tests::payload(&channel.to_string(), "90100", "gateway");
    payload.provider = provider.into();
    let id = custody::stage(
        pool,
        custody::StageRequest {
            payload: &payload,
            home_revision: 0,
            wait_generation: None,
            grace_seconds: 0,
        },
    )
    .await
    .unwrap();
    assert!(
        custody::promote(pool, id, target, None, custody::SwitchReadiness::Wait)
            .await
            .unwrap()
    );
    id
}
