use crate::services::discord::SharedData;
use crate::services::discord::inflight::InflightTurnState;
use crate::services::discord::turn_bridge::headless_delivery::durable_outbox::{
    enqueue_headless_outbox, enqueue_headless_outbox_with_origin,
};
#[cfg(unix)]
use crate::services::discord::turn_bridge::headless_delivery::enqueue_headless_turn_row_for_test;
use crate::services::discord::turn_bridge::headless_delivery::outcome::HeadlessDeliveryOutcome;
use crate::services::discord::turn_bridge::headless_delivery::{
    HeadlessDeliveryArguments, HeadlessDeliveryInputs, assemble_headless_delivery_arguments,
    durable_outbox, enqueue_claimed_headless_delivery, enqueue_headless_delivery,
    headless_direct_fallback_prefers_notify_http,
};
use crate::services::message_outbox::{OutboxEnqueueOutcome, OutboxMessage};
use crate::services::provider::{CancelToken, ProviderKind};
use poise::serenity_prelude::{ChannelId, MessageId};
use std::sync::Arc;

#[path = "observation_tests.rs"]
mod observation_tests;

#[tokio::test]
async fn tui_no_direct_enqueue_keeps_source_until_real_worker_delivery_pg() {
    use crate::server::outbox_worker::{drain_message_outbox_once, origin_fixture::Discord};
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::cluster::intake_router_hook::owner_record::output;
    use crate::services::discord::outbound::raw_output::test_support as recording;
    if recording::isolated(
        concat!(
            module_path!(),
            "::tui_no_direct_enqueue_keeps_source_until_real_worker_delivery_pg"
        )
        .trim_start_matches("agentdesk::"),
    ) {
        return;
    }
    let (_db, pool, _origin) = output::tests::fixture("72280700").await;
    let log = recording::journal().await;
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let mut state = test_inflight_state();
    state.runtime_kind = Some(RuntimeHandoffKind::ClaudeTui);
    state.runtime_kind_unknown_on_disk = false;
    state.delivery_bot = Some("notify".into());
    let provider = ProviderKind::Claude;
    let arguments = assemble_headless_delivery_arguments(
        &state,
        HeadlessDeliveryInputs {
            shared: &shared,
            channel_id: ChannelId::new(72280700),
            owning_user_msg_id: Some(MessageId::new(90001)),
            session_key: None,
            provider: &provider,
            content: "census answer",
            cancel_token: None,
        },
    );
    let mock = Discord::new().await;
    let registry = mock.registry().await;
    let consume = async {
        let row: serde_json::Value =
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                loop {
                    let row: Option<serde_json::Value> = sqlx::query_scalar(
                        "SELECT to_jsonb(m) FROM message_outbox m WHERE content='census answer'",
                    )
                    .fetch_optional(&pool)
                    .await
                    .unwrap();
                    if let Some(row) = row {
                        break row;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
        assert_eq!(
            row["body_census"]["tag"]["binding_mode"], "TUI",
            "a no-direct TUI answer must not lose its source at enqueue"
        );
        assert!(mock.posts().is_empty(), "enqueue is not a wire success");
        assert_eq!(
            drain_message_outbox_once(&Arc::new(pool.clone()), &registry, "census-worker").await,
            1
        );
    };
    let (outcome, ()) = tokio::join!(enqueue_claimed_headless_delivery(None, arguments), consume);
    assert!(matches!(outcome, HeadlessDeliveryOutcome::Delivered));
    recording::flushed().await;
    let rows: Vec<serde_json::Value> = std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .filter(|v: &serde_json::Value| v["kind"] == "target")
        .collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1]["outcome"], "confirmed");
    assert_eq!(rows[1]["census"]["site"], "W17");
    assert_eq!(rows[1]["census"]["binding_mode"], "TUI");
}

fn test_delivery_arguments<'a>(
    shared: &'a Arc<SharedData>,
    state: &'a InflightTurnState,
    provider: &'a ProviderKind,
    content: &'a str,
    cancel_token: Option<&'a CancelToken>,
) -> HeadlessDeliveryArguments<'a> {
    assemble_headless_delivery_arguments(
        state,
        HeadlessDeliveryInputs {
            shared,
            channel_id: ChannelId::new(5191),
            owning_user_msg_id: Some(MessageId::new(8)),
            session_key: Some("headless-seam-test"),
            provider,
            content,
            cancel_token,
        },
    )
}

fn test_inflight_state() -> InflightTurnState {
    InflightTurnState::new(
        ProviderKind::Claude,
        5191,
        None,
        7,
        8,
        9,
        "prompt".to_string(),
        None,
        None,
        None,
        None,
        0,
    )
}

async fn durable_test_pool(
    name: &str,
) -> Option<(
    crate::dispatch::test_support::DispatchPostgresTestDb,
    sqlx::PgPool,
)> {
    let pg_db = crate::dispatch::test_support::DispatchPostgresTestDb::try_create(
        name,
        "durable headless outbox production seam tests",
    )
    .await?;
    let pool = pg_db.connect_and_migrate().await;
    Some((pg_db, pool))
}

async fn durable_enqueue_with(
    pool: &sqlx::PgPool,
    content: &str,
    target: &str,
    owner: Option<u64>,
    session_key: Option<&str>,
    provider: &ProviderKind,
    generation: u64,
    enabled: bool,
) -> OutboxEnqueueOutcome {
    durable_outbox::enqueue_headless_outbox_with_rollout(
        pool,
        OutboxMessage {
            target,
            content,
            bot: "claude",
            source: "headless_turn",
            reason_code: Some("headless.delivery"),
            session_key,
        },
        owner.map(MessageId::new),
        provider,
        generation,
        None,
        (enabled, None),
    )
    .await
    .unwrap()
}

async fn durable_enqueue(
    pool: &sqlx::PgPool,
    content: &str,
    owner: u64,
    session_key: Option<&str>,
) -> OutboxEnqueueOutcome {
    durable_enqueue_with(
        pool,
        content,
        "channel:5191",
        Some(owner),
        session_key,
        &ProviderKind::Claude,
        7,
        true,
    )
    .await
}

fn enqueued_id(outcome: OutboxEnqueueOutcome) -> i64 {
    let OutboxEnqueueOutcome::Enqueued { id } = outcome else {
        panic!("expected enqueued outcome, got {outcome:?}")
    };
    id
}

/// A durable retry that lands on the exact identity keeps the turn that first queued the row.
#[tokio::test]
async fn durable_exact_conflict_keeps_first_producer_turn_nonce_pg() {
    let Some((_pg_db, pool)) = durable_test_pool("agentdesk_headless_producer_turn").await else {
        return;
    };
    let enqueue = |nonce| {
        durable_outbox::enqueue_headless_outbox_with_rollout(
            &pool,
            OutboxMessage {
                target: "channel:5191",
                content: "answer",
                bot: "claude",
                source: "headless_turn",
                reason_code: Some("headless.delivery"),
                session_key: Some("session"),
            },
            Some(MessageId::new(8)),
            &ProviderKind::Claude,
            7,
            None,
            (true, nonce),
        )
    };
    let id = enqueued_id(enqueue(Some("turn-a")).await.unwrap());
    assert_eq!(
        enqueue(Some("turn-b")).await.unwrap(),
        OutboxEnqueueOutcome::Enqueued { id }
    );
    let stored: Option<String> =
        sqlx::query_scalar("SELECT producer_turn_nonce FROM message_outbox WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("read producer turn");
    assert_eq!(stored.as_deref(), Some("turn-a"));
}

/// Turns sharing the bridge's session key still name their own turn on every headless row, so a
/// row of one turn never reads as the other's.
#[cfg(unix)]
#[tokio::test]
async fn turns_sharing_a_session_key_keep_their_own_producer_turn_pg() {
    let Some((_pg_db, pool)) = durable_test_pool("agentdesk_headless_shared_session").await else {
        return;
    };
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let mut ids = Vec::new();
    for nonce in ["turn-a", "turn-b"] {
        let mut state = test_inflight_state();
        state.turn_nonce = Some(nonce.to_string());
        let outcome =
            enqueue_headless_turn_row_for_test(&shared, &state, Some("shared-session"), "answer")
                .await;
        ids.push(enqueued_id(outcome));
    }
    let stored: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT producer_turn_nonce FROM message_outbox WHERE id = ANY($1) ORDER BY id",
    )
    .bind(&ids)
    .fetch_all(&pool)
    .await
    .expect("read producer turns");
    assert_eq!(
        stored,
        [Some("turn-a".to_string()), Some("turn-b".to_string())]
    );
}

#[tokio::test]
async fn durable_concurrent_duplicates_converge_on_one_active_row_pg() {
    let Some((_pg_db, pool)) = durable_test_pool("agentdesk_headless_durable_concurrent").await
    else {
        return;
    };
    let (left, right) = tokio::join!(
        durable_enqueue(&pool, "left rendering", 5191, Some("session")),
        durable_enqueue(&pool, "right rendering", 5191, Some("session")),
    );
    assert_eq!(left, right);
}

#[tokio::test]
async fn output_origin_delayed_producer_consumer_restore_and_old_format_pg() {
    use crate::server::outbox_worker::{drain_message_outbox_once, origin_fixture::Discord};
    use crate::services::cluster::intake_router_hook::owner_record::output::{
        self,
        tests::{fixture, revoke},
    };
    let (_db, pool, origin) = fixture("72280700").await;
    let artifact =
        output::source_artifact(Some(&pool), "claude", "72280700", "90001", None, "answer")
            .await
            .unwrap()
            .unwrap();
    assert_eq!(artifact, origin.seal("answer"));
    let message = crate::services::message_outbox::OutboxMessage {
        target: "channel:72280700",
        content: "answer",
        bot: "notify",
        source: "headless_turn",
        reason_code: Some("headless.delivery"),
        session_key: None,
    };
    let id = match enqueue_headless_outbox(
        &pool,
        message,
        Some(MessageId::new(90001)),
        &ProviderKind::Claude,
        1,
        None,
        (Some(&artifact), None),
    )
    .await
    .unwrap()
    {
        crate::services::message_outbox::OutboxEnqueueOutcome::Enqueued { id } => id,
        other => panic!("real producer must enqueue: {other:?}"),
    };
    let stored: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT output_origin FROM message_outbox WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        stored,
        Some(serde_json::to_value(&artifact).unwrap()),
        "the first insert must durably carry the original stamp"
    );
    let mock = Discord::new().await;
    let registry = mock.registry().await;
    let pool = Arc::new(pool);
    assert_eq!(
        drain_message_outbox_once(&pool, &registry, "origin-consumer").await,
        1
    );
    let status: String = sqlx::query_scalar("SELECT status FROM message_outbox WHERE id=$1")
        .bind(id)
        .fetch_one(pool.as_ref())
        .await
        .unwrap();
    assert_eq!(status, "sent");
    assert_eq!(mock.posts().len(), 1);
    revoke(&pool, &origin).await;
    for stamp in [
        stored,
        None,
        Some(serde_json::json!({"old":"unrecognized"})),
    ] {
        sqlx::query("UPDATE message_outbox SET status='pending',output_origin=$2,claimed_at=NULL,claim_owner=NULL,next_attempt_at=NULL WHERE id=$1")
            .bind(id).bind(stamp).execute(pool.as_ref()).await.unwrap();
        assert_eq!(
            drain_message_outbox_once(&pool, &registry, "restored-consumer").await,
            1
        );
        let status: String = sqlx::query_scalar("SELECT status FROM message_outbox WHERE id=$1")
            .bind(id)
            .fetch_one(pool.as_ref())
            .await
            .unwrap();
        assert_eq!(
            status, "held",
            "revoked, legacy, or malformed artifacts remain held"
        );
        assert_eq!(
            mock.posts().len(),
            1,
            "restoring old output must not emit another POST"
        );
    }
    sqlx::query("UPDATE message_outbox SET status='pending',claimed_at=NULL,claim_owner=NULL,next_attempt_at=NULL WHERE id=$1").bind(id).execute(pool.as_ref()).await.unwrap();
    sqlx::query("ALTER TABLE message_outbox RENAME COLUMN output_origin TO unavailable_origin")
        .execute(pool.as_ref())
        .await
        .unwrap();
    assert_eq!(
        drain_message_outbox_once(&pool, &registry, "lookup-error-consumer").await,
        1
    );
    assert_eq!(
        mock.posts().len(),
        1,
        "PG stamp read error must emit zero raw effects"
    );
    let status: String = sqlx::query_scalar("SELECT status FROM message_outbox WHERE id=$1")
        .bind(id)
        .fetch_one(pool.as_ref())
        .await
        .unwrap();
    assert_ne!(status, "sent");
    sqlx::query("ALTER TABLE message_outbox RENAME COLUMN unavailable_origin TO output_origin")
        .execute(pool.as_ref())
        .await
        .unwrap();
    // The explicit rollout branch must also keep its existing dedupe authority and original stamp.
    let result = enqueue_headless_outbox_with_origin(
        &pool,
        message,
        Some(MessageId::new(90001)),
        &ProviderKind::Claude,
        2,
        None,
        (true, Some(&artifact), None),
    )
    .await
    .unwrap();
    let id = match result {
        crate::services::message_outbox::OutboxEnqueueOutcome::Enqueued { id } => id,
        other => panic!("{other:?}"),
    };
    let saved: serde_json::Value =
        sqlx::query_scalar("SELECT output_origin FROM message_outbox WHERE id=$1")
            .bind(id)
            .fetch_one(pool.as_ref())
            .await
            .unwrap();
    assert_eq!(saved, serde_json::to_value(&artifact).unwrap());
    let changed_message = crate::services::message_outbox::OutboxMessage {
        content: "changed answer",
        ..message
    };
    let changed_artifact = origin.seal(changed_message.content);
    let reused = enqueue_headless_outbox_with_origin(
        &pool,
        changed_message,
        Some(MessageId::new(90001)),
        &ProviderKind::Claude,
        2,
        None,
        (true, Some(&changed_artifact), None),
    )
    .await
    .unwrap();
    assert_eq!(
        reused,
        crate::services::message_outbox::OutboxEnqueueOutcome::Enqueued { id }
    );
    let stored: (String, serde_json::Value) =
        sqlx::query_as("SELECT content,output_origin FROM message_outbox WHERE id=$1")
            .bind(id)
            .fetch_one(pool.as_ref())
            .await
            .unwrap();
    assert_eq!(stored, (message.content.to_string(), saved));
    let mut wrong = serde_json::to_value(&artifact).unwrap();
    wrong["origin"]["nonce"] = serde_json::json!("different-episode");
    let wrong: output::Artifact = serde_json::from_value(wrong).unwrap();
    assert!(
        enqueue_headless_outbox_with_origin(
            &pool,
            message,
            Some(MessageId::new(90001)),
            &ProviderKind::Claude,
            2,
            None,
            (true, Some(&wrong), None),
        )
        .await
        .is_err()
    );
}
