use crate::db::replay_disposition::{
    hold_notice::NoticeRouting,
    write::{self, BeginFrom, CanonicalInput, EffectProjection},
};
use crate::services::discord::replay_policy::recovery::*;
use crate::services::{
    discord::{inflight, recovery_engine::o_cut_recorder, runtime_store},
    provider::ProviderKind,
};
use sqlx::PgPool;

type StoredAttempt = (
    i64,
    String,
    Option<String>,
    Option<String>,
    Option<serde_json::Value>,
);

const ROUTING: NoticeRouting<'static> = NoticeRouting {
    bot: "notify",
    session_key: None,
};

fn state(n: u64) -> inflight::InflightTurnState {
    let mut s = inflight::InflightTurnState::new(
        ProviderKind::Codex,
        7_330_600 + n * 10,
        None,
        7,
        7_331_600 + n * 10,
        7_332_600 + n * 10,
        "original recovery input".into(),
        None,
        Some(format!("p5-recovery-{n}")),
        None,
        None,
        0,
    );
    s.full_response = format!("captured local restart {n}");
    s
}

async fn begin(
    pool: &PgPool,
    s: &mut inflight::InflightTurnState,
    target: &str,
    owner: &str,
) -> write::ExactAttempt {
    let input = CanonicalInput {
        request_key: format!("p5-recovery:{}", s.channel_id),
        provider: s.provider.clone(),
        channel: s.channel_id.to_string(),
        sources: vec![s.user_msg_id.to_string()],
        original_text: s.user_text.clone(),
        owner_id: s.request_owner_user_id.to_string(),
        agent_id: String::new(),
        attachments: serde_json::json!([]),
        reply_context: None,
        provenance: "new_input",
    };
    let r = write::register_or_reuse(pool, &input, target)
        .await
        .unwrap();
    let attempt = write::begin(
        pool,
        r.id,
        BeginFrom::Registered {
            nonce: r.episode_nonce.as_deref().unwrap(),
        },
        &EffectProjection {
            effect_target: "provider_start",
            input_hash: "prepared",
            binding: &serde_json::json!({"turn_nonce":s.turn_nonce,"user_msg_id":s.user_msg_id}),
        },
        owner,
    )
    .await
    .unwrap();
    s.replay_receipt_id = Some(r.id);
    attempt.into_parts().0
}

#[tokio::test]
async fn sealed_snapshot_retains_the_original_root_lock_after_loader_handle_drop_pg() {
    let _env = crate::config::TestRuntimeRootGuard::new();
    let root = runtime_store::agentdesk_root().unwrap();
    std::fs::create_dir_all(root.join("runtime")).unwrap();
    let loader = crate::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let target = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let mut saved = state(80);
    saved.user_text = "  raw recovery input\n ".into();
    let attempt = begin(&pool, &mut saved, &target, "previous-process").await;
    inflight::save_inflight_state_create_new(&saved).unwrap();
    let snapshot = LocalSnapshot::load(Some(&loader), &saved).unwrap();
    crate::services::discord::replay_policy::recovery::assert_snapshot_identity_for_test(
        &snapshot,
        &saved.user_text,
        crate::domain::process_incarnation::incarnation(),
    );
    drop(loader);
    assert!(
        crate::services::dcserver_singleton::acquire_for_tests(&root).is_err(),
        "the sealed snapshot retains the original singleton lock"
    );
    let other = tempfile::tempdir().unwrap();
    let _other = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        other.path(),
    );
    let capture = serde_json::json!({"raw":" original root capture ","unknown":{"kept":true}});
    write::recover_hold_notice(
        &pool,
        attempt.receipt_id(),
        &saved.provider,
        &saved.channel_id.to_string(),
        Some(&snapshot),
        Some(&capture),
        ROUTING,
    )
    .await
    .unwrap();
    let held: (String, String, String, serde_json::Value) = sqlx::query_as(
        "SELECT replay_disposition,replay_episode_nonce,replay_owner_incarnation,replay_preserved FROM intake_outbox WHERE id=$1"
    ).bind(attempt.receipt_id()).fetch_one(&pool).await.unwrap();
    assert_eq!(held.0, "withheld");
    assert_eq!(held.1, attempt.nonce());
    assert_eq!(held.2, "previous-process");
    assert_eq!(held.3["recovery_snapshot"], capture);
    assert!(crate::services::dcserver_singleton::acquire_for_tests(&root).is_err());
    drop(snapshot);
    assert!(
        crate::services::dcserver_singleton::acquire_for_tests(&root).is_ok(),
        "dropping the last sealed snapshot releases its original root"
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn existing_withheld_current_owner_restores_without_a_local_root_proof_pg() {
    let _env = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let target = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let mut saved = state(81);
    let current = crate::domain::process_incarnation::incarnation();
    let attempt = begin(&pool, &mut saved, &target, current).await;
    let preserved = serde_json::json!({"legacy":{"raw":" untouched "}});
    write::withhold(&pool, &attempt, "existing held request", &preserved)
        .await
        .unwrap();
    assert!(LocalSnapshot::load(None, &saved).is_none());
    let first = write::recover_hold_notice(
        &pool,
        attempt.receipt_id(),
        &saved.provider,
        &saved.channel_id.to_string(),
        None,
        None,
        ROUTING,
    )
    .await
    .unwrap();
    let restored = write::recover_hold_notice(
        &pool,
        attempt.receipt_id(),
        &saved.provider,
        &saved.channel_id.to_string(),
        None,
        None,
        ROUTING,
    )
    .await
    .unwrap();
    assert_eq!(restored, first);
    let mut legacy = state(82);
    let old = begin(&pool, &mut legacy, &target, current).await;
    // Seed the old persisted format before withholding; the held-row fence stays enabled.
    let old_notice = serde_json::json!({
        "legacy":{"raw":" untouched "},
        "stale_replay_notice":{
            "dedupe_key":format!("stale_replay_withheld:{}", old.receipt_id()),
            "outbox_id":987654321
        }
    });
    write::withhold(
        &pool,
        &old,
        "legacy notice whose delivery was collected",
        &old_notice,
    )
    .await
    .unwrap();
    let restored_old = write::recover_hold_notice(
        &pool,
        old.receipt_id(),
        &legacy.provider,
        &legacy.channel_id.to_string(),
        None,
        None,
        ROUTING,
    )
    .await
    .unwrap();
    assert_eq!(restored_old.outbox_id, 987654321);
    assert_eq!(
        restored_old.hold_nonce, None,
        "missing legacy notice nonce remains distinct from empty"
    );
    let held: (String, String, String, serde_json::Value, i64) = sqlx::query_as(
        "SELECT replay_disposition,replay_episode_nonce,replay_owner_incarnation,replay_preserved,(SELECT count(*) FROM message_outbox) FROM intake_outbox WHERE id=$1"
    ).bind(attempt.receipt_id()).fetch_one(&pool).await.unwrap();
    assert_eq!(held.0, "withheld");
    assert_eq!(held.1, attempt.nonce());
    assert_eq!(held.2, current);
    assert_eq!(held.3["legacy"], preserved["legacy"]);
    assert_eq!(held.4, 1);
    pool.close().await;
    db.drop().await;
}
