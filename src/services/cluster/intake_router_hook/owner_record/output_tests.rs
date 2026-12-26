use crate::services::cluster::intake_router_hook::owner_record::output::tests::*;
use crate::services::cluster::intake_router_hook::owner_record::output::*;
use crate::services::cluster::intake_router_hook::owner_record::{OwnerIdentity, custody};

#[tokio::test]
async fn output_origin_withheld_source_never_authorizes_fresh_effect_pg() {
    let (_db, pool, origin) = fixture("7336906").await;
    let scope = Scope {
        pool: pool.clone(),
        provider: "claude".into(),
        execution: None,
    };
    let artifact = origin.seal("answer");
    let mut tx = pool.begin().await.unwrap();
    custody::lock(
        &mut tx,
        &OwnerIdentity::new("claude", origin.channel_for_test()),
    )
    .await
    .unwrap();
    crate::db::replay_disposition::write::withhold_owner_loss_on_tx(
        &mut tx,
        origin.receipt_for_test(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert!(
        scope
            .acquire_for_test(origin.channel_for_test(), "answer", Some(&artifact))
            .await
            .is_err()
    );
}
