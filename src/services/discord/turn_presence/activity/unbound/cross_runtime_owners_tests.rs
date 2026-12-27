use crate::services::provider::ProviderKind;
use std::sync::Arc;

const TARGET: u64 = 69_184_101;

async fn insert_receipt(
    pool: &sqlx::PgPool,
    id: &str,
    key: &str,
    turn: Option<&str>,
    channel: u64,
) {
    sqlx::query("INSERT INTO routine_runs (id, routine_id, status, owned_tmux_session, turn_id, result_json) VALUES ($1, 'r', 'succeeded', $2, $3, $4)")
        .bind(id).bind(key).bind(turn)
        .bind(serde_json::json!({"channel_id": channel.to_string()}))
        .execute(pool).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn admitted_hosted_first_create_refuses_stale_nonce_and_receipt_witnesses_pg() {
    use crate::services::discord::adk_session;
    use crate::services::discord::health::HealthRegistry;
    use crate::services::discord::make_shared_data_for_tests_with_storage as make;
    use crate::services::discord::turn_presence::activity::unbound::live::fixture_tests::Rig;
    use crate::services::discord::turn_presence::activity::unbound::live::marker_path;
    use crate::services::discord::turn_presence::activity::{Activity, observed, reading_now};

    let mut rig = Rig::new_on(make, TARGET + 31, true, false).await;
    let provider = ProviderKind::Claude;
    let registry = Arc::new(HealthRegistry::new());
    Arc::get_mut(&mut rig.shared).unwrap().health_registry = (&registry).into();
    let pool = rig.shared.pg_pool.as_ref().unwrap();
    let mut foreign = make(Some(pool.clone()));
    let runtime = Arc::get_mut(&mut foreign).unwrap();
    runtime.token_hash = "cross-runtime-foreign".into();
    runtime.health_registry = (&registry).into();
    registry.register("claude".into(), rig.shared.clone()).await;
    registry.register("claude".into(), foreign.clone()).await;
    let _confirmation = crate::services::tui_o::turn_mode::TestConfirmation::new(rig.channel.get());
    let marker = marker_path(&rig.name(), "spawn_nonce");
    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
    std::fs::write(&marker, "earlier-incarnation").unwrap();

    let earlier = reading_now(&rig.shared, &provider, rig.channel).await;
    assert_eq!(earlier.observed, observed(Activity::Idle, "no_session"));
    assert!(earlier.publish_if_current(|| ()).await.is_some());
    std::fs::write(marker, "next-incarnation").unwrap();
    assert!(earlier.publish_if_current(|| ()).await.is_none());

    let current = reading_now(&rig.shared, &provider, rig.channel).await;
    assert_eq!(current.observed, observed(Activity::Idle, "no_session"));
    assert!(current.publish_if_current(|| ()).await.is_some());
    let key =
        adk_session::build_namespaced_session_key(&foreign.token_hash, &provider, &rig.name());
    sqlx::query("INSERT INTO routines (id, script_ref, name) VALUES ('r', 'r.js', 'r')")
        .execute(pool)
        .await
        .unwrap();
    insert_receipt(
        pool,
        "self-receipt",
        &key,
        Some("turn-self"),
        rig.channel.get(),
    )
    .await;
    assert!(current.publish_if_current(|| ()).await.is_none());
    let held = reading_now(&rig.shared, &provider, rig.channel).await;
    assert_eq!(
        held.observed,
        observed(Activity::Unknown, "session_identity_unresolved")
    );
}
