use crate::services::discord::turn_presence::activity::unbound::cross_runtime_owners::OwnerEvidence;
use crate::services::provider::ProviderKind;
use std::sync::Arc;

const NAME: &str = "AgentDesk-codex-routine-cross-owner";
const TARGET: u64 = 69_184_101;
const FOREIGN: u64 = 69_184_901;

fn owner(proof: &OwnerEvidence) -> Option<u64> {
    proof.effective_owners(TARGET)[NAME]
}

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
async fn registered_runtime_receipt_evidence_uses_foreign_token_pg() {
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::discord::{
        adk_session, health::HealthRegistry, make_shared_data_for_tests_with_storage,
    };
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query("INSERT INTO routines (id, script_ref, name) VALUES ('r', 'r.js', 'r')")
        .execute(&pool)
        .await
        .unwrap();
    let registry = Arc::new(HealthRegistry::new());
    let mut caller = make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let caller_mut = Arc::get_mut(&mut caller).unwrap();
    caller_mut.token_hash = "receipt-caller".into();
    caller_mut.health_registry = (&registry).into();
    let mut foreign = make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let foreign_mut = Arc::get_mut(&mut foreign).unwrap();
    foreign_mut.provider = ProviderKind::Codex;
    foreign_mut.token_hash = "receipt-foreign".into();
    registry.register("claude".into(), caller.clone()).await;
    registry.register("codex".into(), foreign.clone()).await;
    let membership = registry.unbound_runtime_snapshot().await;
    assert_eq!(membership.entries.len(), 2);
    let names = [NAME.to_owned()];
    let before = OwnerEvidence::collect(&names, &pool, &membership.entries, 0)
        .await
        .unwrap();
    assert_eq!(owner(&before), None);
    let key =
        adk_session::build_namespaced_session_key(&foreign.token_hash, &ProviderKind::Codex, NAME);
    insert_receipt(&pool, "foreign-valid", &key, Some("turn-f"), FOREIGN).await;
    let valid = OwnerEvidence::collect(&names, &pool, &membership.entries, 0)
        .await
        .unwrap();
    assert_eq!(
        owner(&valid),
        Some(FOREIGN),
        "registered foreign token receipt was not queried"
    );
    assert_eq!(
        valid.routines.as_ref().unwrap().keys[&key].rows[0].id,
        "foreign-valid"
    );
    assert_ne!(before, valid);
    let second_key =
        adk_session::build_namespaced_session_key(&caller.token_hash, &ProviderKind::Claude, NAME);
    insert_receipt(
        &pool,
        "caller-conflict",
        &second_key,
        Some("turn-c"),
        FOREIGN + 1,
    )
    .await;
    let conflict = OwnerEvidence::collect(&names, &pool, &membership.entries, 0)
        .await
        .unwrap();
    assert_eq!(owner(&conflict), None);
    sqlx::query("DELETE FROM routine_runs WHERE id = 'caller-conflict'")
        .execute(&pool)
        .await
        .unwrap();
    insert_receipt(&pool, "foreign-invalid", &key, None, FOREIGN).await;
    let invalid = OwnerEvidence::collect(&names, &pool, &membership.entries, 0)
        .await
        .unwrap();
    assert_eq!(
        owner(&invalid),
        None,
        "invalid historical receipt was hidden"
    );
    assert_eq!(invalid.routines.as_ref().unwrap().keys[&key].rows.len(), 2);
    insert_receipt(&pool, "foreign-self", &key, Some("turn-self"), TARGET).await;
    let self_claim = OwnerEvidence::collect(&names, &pool, &membership.entries, 0)
        .await
        .unwrap();
    assert_eq!(
        owner(&self_claim),
        Some(TARGET),
        "started self claim lost to invalid history"
    );
    pool.close().await;
    let failed = OwnerEvidence::collect(&names, &pool, &membership.entries, 0)
        .await
        .unwrap();
    assert!(failed.routines.is_err());
    assert_eq!(owner(&failed), None);
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn admitted_herdr_first_create_refuses_stale_nonce_and_receipt_witnesses_pg() {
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
    runtime.provider = ProviderKind::Codex;
    runtime.token_hash = "cross-runtime-foreign".into();
    runtime.health_registry = (&registry).into();
    registry.register("claude".into(), rig.shared.clone()).await;
    registry.register("codex".into(), foreign.clone()).await;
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
    let key = adk_session::build_namespaced_session_key(
        &foreign.token_hash,
        &ProviderKind::Codex,
        &rig.name(),
    );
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
