use super::*;
use crate::services::cluster::intake_router_hook::owner_record::{
    custody, output, plan, snapshot::tests::Fixture,
};

pub async fn admission(pool: &PgPool, provider: &str, channel: u64, target: &str) -> i64 {
    sqlx::query("INSERT INTO agents(id,name,provider) VALUES('custody-agent','owner fixture',$1) ON CONFLICT(id) DO NOTHING")
        .bind(provider).execute(pool).await.unwrap();
    admit(pool, provider, channel, target, None).await
}

pub async fn thread_admission(parent: &Fixture, channel: u64, target: &str) -> i64 {
    admit(&parent.pool, "claude", channel, target, Some(parent)).await
}

async fn admit(
    pool: &PgPool,
    provider: &str,
    channel: u64,
    target: &str,
    parent: Option<&Fixture>,
) -> i64 {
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
    if let Some(parent) = parent {
        let identity = OwnerIdentity::new(provider, &payload.channel_id);
        let mut context = parent.context();
        context.fixed = true;
        context.pair = [target.into(), target.into()];
        let observed = parent.observe(&identity, &context).await;
        let mut tx = pool.begin().await.unwrap();
        plan::save_on_tx(&mut tx, &identity, id, &observed)
            .await
            .unwrap()
            .expect("thread reply must have an execution home");
        tx.commit().await.unwrap();
    }
    assert!(
        custody::promote(pool, id, target, None, custody::SwitchReadiness::Wait)
            .await
            .unwrap()
    );
    id
}

#[test]
fn retired_host_cannot_be_adopted_from_a_stored_native_receipt() {
    for host in ["tmux", "process"] {
        let binding = serde_json::json!({"host":host,"owner":"retired-owner","execution_nonce":"retired-incarnation"});
        assert!(
            matches!(
                validate_stored("claude", 8486011, "mac-a", &binding),
                Err(NativeRefFailure::Malformed)
            ),
            "{host}"
        );
    }
}
