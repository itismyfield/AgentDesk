use super::*;
use crate::services::cluster::intake_router_hook::owner_record::{
    custody, output, plan, snapshot::tests::Fixture,
};
use crate::services::tui_prompt_dedupe::binding_context::{BindingContext, PreparedIncarnation};
use serde_json::json;

pub fn fresh_permit(provider: &str, channel: u64, executor: &str) -> Arc<OwnerPermit> {
    Arc::new(OwnerPermit {
        pool: sqlx::postgres::PgPoolOptions::new().connect_lazy_with(Default::default()),
        identity: OwnerIdentity::new(provider, &channel.to_string()),
        executor: executor.into(),
        generation: 1,
        project_run: None,
        session_ref: SessionRef::Fresh,
        gate: OwnershipGate::for_execution(1).shared(),
    })
}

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

pub fn native_for(channel: u64, provider: &str) -> serde_json::Value {
    let owner = format!("cleanup-fixture-{channel}");
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let root = session_host::current_tmux_owner_marker();
    PreparedIncarnation::create(BindingContext {
        schema: 1,
        provider: provider.into(),
        created_at: chrono::Utc::now(),
        execution_nonce: nonce.clone(),
        tmux_session: owner.clone(),
        channel_id: Some(channel),
        owner_runtime_root: root.clone(),
        host: Some("mac-a".into()),
        expected_native_session_id: None,
        launch_mode: "fresh".into(),
        provider_root: None,
        first_prompt_digest: None,
        source_policy: None,
        resume_start: None,
    })
    .unwrap();
    let marker = session_host::session_temp_path(&owner, "spawn_nonce");
    std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
    std::fs::write(marker, &nonce).unwrap();
    json!({"host":"herdr_core","endpoint":"mac-a","owner":owner,"root":root,"execution_nonce":nonce})
}

#[test]
fn retired_host_cannot_be_adopted_from_a_stored_native_receipt() {
    let channel = 8486011;
    let mut binding = native_for(channel, "claude");
    let validate = |binding: &Value| validate_local("claude", channel, "mac-a", binding);
    validate(&binding).unwrap();
    for host in ["process", "tmux", "unknown"] {
        binding["host"] = json!(host);
        assert!(
            matches!(validate(&binding), Err(NativeRefFailure::Malformed)),
            "{host}"
        );
    }
    binding.as_object_mut().unwrap().remove("host");
    assert!(matches!(
        validate(&binding),
        Err(NativeRefFailure::Malformed)
    ));
}
