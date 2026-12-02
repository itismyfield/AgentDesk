use super::*;
#[cfg(test)]
use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::services::session_host::ServerWitness;
use crate::services::session_host::policy::consent::{
    ConsentKey, ConsentStore, IntentRef, Preview, Question,
};
#[cfg(test)]
use sha2::{Digest, Sha256};

pub async fn setup(
    pool: &PgPool,
    channel: &str,
) -> (
    IntakeOutboxRow,
    tempfile::TempDir,
    ConsentStore,
    crate::services::session_host::policy::consent::Consent,
    IntentRef,
) {
    let id = super::super::owner_fence_pg_tests::seed(pool, channel, "spawned", true).await;
    let row = sqlx::query_as::<_, IntakeOutboxRow>("SELECT * FROM intake_outbox WHERE id=$1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let store = ConsentStore::new(Some(temp.path().join("consents")));
    let intent = IntentRef {
        store: "intake_outbox".into(),
        id: id.to_string(),
        provider: row.provider.clone(),
        channel: channel.parse().unwrap(),
        source_message: channel.parse().unwrap(),
        fifo: row.attempt_no as u64,
    };
    let mut witness = ServerWitness::for_test(7);
    witness.socket = "/fixture/socket".into();
    let consent = store
        .hold(
            Question {
                key: ConsentKey {
                    node: "one".into(),
                    user: 501,
                    socket: "/fixture/socket".into(),
                    named_session: "agentdesk".into(),
                    config: "/fixture/config.toml".into(),
                    target: "/fixture/target.toml".into(),
                },
                preview: Preview {
                    revision: 1,
                    witness,
                    target_hash: [1; 32],
                    chain_hash: [2; 32],
                    checker_hash: [3; 32],
                },
                owner: 1,
                bot: 2,
                provider: "claude".into(),
                channel: intent.channel,
                message: 4,
                intent: intent.clone(),
            },
            100,
        )
        .unwrap()
        .into_consent();
    (row, temp, store, consent, intent)
}

#[tokio::test]
async fn consent_handoff_releases_original_row_once_across_nonce_and_reclaim_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (row, _temp, store, consent, intent) = setup(&pool, "891202").await;
    let prior_payload: serde_json::Value = sqlx::query_scalar(
        "SELECT jsonb_build_array(id, target_instance_id, forwarded_by_instance_id,
         required_labels, execution_requirements, attachment_refs, channel_id, user_msg_id,
         replay_source_message_ids, request_owner_id, request_owner_name, user_text,
         reply_context, has_reply_boundary, dm_hint, turn_kind, merge_consecutive,
         reply_to_user_message, defer_watcher_resume, wait_for_completion, preserve_on_cancel,
         agent_id, provider, attempt_no, parent_outbox_id, admission_kind, home_epoch)
         FROM intake_outbox WHERE id=$1",
    )
    .bind(row.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        payload(&row).unwrap(),
        hex::encode(Sha256::digest(serde_json::to_vec(&prior_payload).unwrap())),
        "prior null-stamped consent custody digest must stay compatible"
    );
    hold_before_effects(&pool, &row, &store, &consent, &intent)
        .await
        .unwrap();
    release(
        &pool,
        row.id,
        "claude",
        intent.channel,
        intent.source_message,
        intent.fifo,
        (
            &crate::services::session_host::policy::durable::key(&consent.key).unwrap(),
            &consent.nonce,
        ),
    )
    .await
    .unwrap();
    let released = super::super::owner_fence_pg_tests::snapshot(&pool, row.id).await;
    assert_eq!(
        released["status"], "pending",
        "consent_handoff_original_row_becomes_pending_contract"
    );
    assert_eq!(released["attempt_no"], row.attempt_no);
    assert_eq!(released["user_text"], row.user_text);
    sqlx::query("UPDATE intake_outbox SET status='spawned', claim_owner='token' WHERE id=$1")
        .bind(row.id)
        .execute(&pool)
        .await
        .unwrap();
    let reclaimed = super::super::owner_fence_pg_tests::snapshot(&pool, row.id).await;
    release(
        &pool,
        row.id,
        "claude",
        intent.channel,
        intent.source_message,
        intent.fifo,
        (
            &crate::services::session_host::policy::durable::key(&consent.key).unwrap(),
            &consent.nonce,
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        super::super::owner_fence_pg_tests::snapshot(&pool, row.id).await,
        reclaimed,
        "consent_handoff_replay_never_rearms_a_reclaimed_payload_contract"
    );
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM intake_outbox WHERE channel_id=$1")
        .bind(&row.channel_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        count, 1,
        "consent_handoff_never_mints_new_attempt_or_row_contract"
    );
    pool.close().await;
    db.drop().await;
}

pub async fn hold_before_effects(
    pool: &PgPool,
    row: &IntakeOutboxRow,
    store: &ConsentStore,
    expected: &crate::services::session_host::policy::consent::Consent,
    intent: &IntentRef,
) -> Result<(), String> {
    let current = store
        .load(&expected.key)?
        .ok_or("consent custody missing")?;
    if current != *expected || !current.unresolved_intents().contains(intent) {
        return Err(
            "before-effects consent custody does not identify this exact worker payload".into(),
        );
    }
    let input = HoldInput::checked(
        &project(row),
        intent,
        crate::services::session_host::policy::durable::key(&current.key)?,
    )?;
    super::hold_before_effects(
        pool,
        crate::intake_consent_authority::BeforeEffects::for_test(row),
        input,
    )
    .await
}

#[tokio::test]
async fn consent_before_record_rearm_is_once_across_concurrency_and_reclaim_pg() {
    use crate::services::cluster::intake_worker::BeforeEffects;
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (original, _root, store, consent, intent) = setup(&pool, "891240").await;
    let (first, concurrent) = tokio::join!(
        return_before_record(&pool, BeforeEffects::for_test(&original)),
        return_before_record(&pool, BeforeEffects::for_test(&original)),
    );
    assert_eq!(
        u8::from(first.unwrap()) + u8::from(concurrent.unwrap()),
        1,
        "consent_before_record_concurrent_rearm_once_contract"
    );
    let rearmed = super::super::owner_fence_pg_tests::snapshot(&pool, original.id).await;
    let claim =
        super::super::claim_pending_for_target(&pool, "fence-worker", "claude", "second-claim")
            .await
            .unwrap()
            .unwrap();
    assert_eq!(claim.id, original.id);
    assert!(
        super::super::mark_accepted(&pool, original.id, "second-claim")
            .await
            .unwrap()
    );
    assert!(
        super::super::mark_spawned(&pool, original.id, "second-claim")
            .await
            .unwrap()
    );
    let reclaimed: IntakeOutboxRow = sqlx::query_as("SELECT * FROM intake_outbox WHERE id=$1")
        .bind(original.id)
        .fetch_one(&pool)
        .await
        .unwrap();
    let before = super::super::owner_fence_pg_tests::snapshot(&pool, original.id).await;
    assert_eq!(
        before["last_error"], rearmed["last_error"],
        "consent_rearm_marker_survives_claim_contract"
    );
    assert!(
        !return_before_record(&pool, BeforeEffects::for_test(&reclaimed))
            .await
            .unwrap(),
        "consent_before_record_rearm_once_across_claim_contract"
    );
    assert_eq!(
        super::super::owner_fence_pg_tests::snapshot(&pool, original.id).await,
        before,
        "consent_before_record_exhaustion_preserves_spawned_and_timestamp_contract"
    );
    hold_before_effects(&pool, &reclaimed, &store, &consent, &intent)
        .await
        .unwrap();
    let held = super::super::owner_fence_pg_tests::snapshot(&pool, original.id).await;
    assert!(
        held["last_error"].as_str().unwrap().starts_with(PREFIX),
        "consent_before_record_successful_retry_replaces_only_owned_marker_contract"
    );
    assert_eq!(held["status"], "spawned");
    pool.close().await;
    db.drop().await;
}

