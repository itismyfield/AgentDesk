use super::*;
use crate::services::cluster::intake_router_hook::owner_record::{custody, output};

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

#[cfg(test)]
#[test]
fn retired_host_cannot_be_adopted_from_a_stored_native_receipt() {
    let binding = serde_json::json!({"host":"tmux","owner":"retired-owner","execution_nonce":"retired-incarnation"});
    assert!(matches!(
        validate_local("claude", 8486011, "mac-a", &binding),
        Err(NativeRefFailure::Malformed)
    ));
}
