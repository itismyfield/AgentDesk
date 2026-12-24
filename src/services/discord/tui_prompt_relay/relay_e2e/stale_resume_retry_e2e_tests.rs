//! Stale-resume auto-retry e2e: a rejected resume id is re-dispatched once on a fresh
//! session, leaving Discord with the recovery notice and a single answer.

use std::time::Duration;

use super::{ProviderStub, RelayE2eHarness};

const A_MESSAGE_ID: u64 = 940_487_400_000_031;
const B_MESSAGE_ID: u64 = 940_487_400_000_032;
const RECOVERY_NOTICE: &str = "↻ 세션 복구 중... 잠시 후 자동으로 이어갑니다.";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_resume_retry_turns_first_placeholder_into_notice_and_answers_once() {
    let name = concat!(
        module_path!(),
        "::stale_resume_retry_turns_first_placeholder_into_notice_and_answers_once"
    );
    if !crate::services::tui_o::cutover::test_override::in_empty_list_process(name) {
        return;
    }
    let harness = RelayE2eHarness::start_with_provider(ProviderStub::StaleResumeThenSuccess).await;
    harness.cache_relay_transport();

    // The mock fails the first placeholder POST, so a throwaway turn absorbs it.
    let mut released = harness.subscribe_completions();
    let _a_guard = harness
        .spawn_turn_held_at_placeholder(
            A_MESSAGE_ID,
            "absorbs the parked placeholder",
            super::PLACEHOLDER_HOLD_LIMIT,
        )
        .await;
    harness.release_held_placeholder();
    tokio::time::timeout(Duration::from_secs(2), released.recv())
        .await
        .expect("A placeholder-failure release must publish a completion event")
        .expect("completion bus open");

    harness
        .deliver_user_message(
            B_MESSAGE_ID,
            "B resumes a session the provider no longer has",
        )
        .await
        .expect("B traverses FullEvent intake");
    let answered = super::wait_until(Duration::from_secs(10), {
        let messages = harness.mock.messages.clone();
        move || {
            let messages = messages.clone();
            Box::pin(async move {
                let messages = messages.lock().expect("mock messages");
                messages.values().any(|message| message.content == "ok")
            })
        }
    })
    .await;
    assert!(answered, "retry must answer B: {:?}", harness.messages());
    // Outlasts the two-second deferred delay, so a second retry would be observable.
    assert!(
        !harness
            .wait_for_placeholder_posts(4, Duration::from_secs(3))
            .await
    );

    // The failed attempt's placeholder ends as the notice, never the provider error;
    // the retry posts its own reply to B, and the answer appears exactly once.
    let messages = harness.messages();
    let contents: Vec<&str> = messages
        .iter()
        .map(|(_, content)| content.as_str())
        .collect();
    assert_eq!(
        contents.len(),
        3,
        "notice, one answer, one summary: {contents:?}"
    );
    assert_eq!(&contents[..2], [RECOVERY_NOTICE, "ok"]);
    crate::services::turn_summary_line::assert_completed_footer(contents[2]);
    assert_eq!(
        messages[1].0,
        Some(B_MESSAGE_ID),
        "the retry must reply to B"
    );
    let unhandled = harness.unhandled_requests();
    assert!(
        unhandled.is_empty(),
        "mock Discord swallowed production calls as 404: {unhandled:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dispatched_sessions_inline_media_clear_invalidates_only_matching_selector_pg() {
    use crate::services::discord::{
        adk_session, rebind_channel_session, resume_launch_state_for_tests,
    };

    let name = concat!(
        module_path!(),
        "::dispatched_sessions_inline_media_clear_invalidates_only_matching_selector_pg"
    );
    if !crate::services::tui_o::cutover::test_override::in_empty_list_process(name) {
        return;
    }
    let (harness, database) = agy_with_storage().await;
    let shared = &harness.shared;
    let pool = shared.pg_pool.clone().unwrap();
    let channel = harness.channel_id;
    let other = super::ChannelId::new(channel.get() + 1);
    let provider = &harness.data.provider;
    for (index, target) in [channel, other].into_iter().enumerate() {
        let key = adk_session::build_namespaced_session_key(
            &shared.token_hash,
            provider,
            &format!("AgentDesk-antigravity-media-{index}"),
        );
        rebind_channel_session(
            shared,
            target,
            harness.root.path().to_str().unwrap(),
            super::SESSION_UUID,
        )
        .await;
        sqlx::query("INSERT INTO sessions (session_key, provider, identity_kind, discord_token_hash, channel_id, claude_session_id, raw_provider_session_id)
                     VALUES ($1, 'antigravity', 'discord_channel', $2, $3, $4, $4)")
            .bind(key).bind(&shared.token_hash).bind(target.get().to_string()).bind(super::SESSION_UUID)
            .execute(&pool).await.unwrap();
    }
    let key = adk_session::build_namespaced_session_key(
        &shared.token_hash,
        provider,
        "AgentDesk-antigravity-media-0",
    );
    clear_selector(&harness, &key).await;
    assert_eq!(
        resume_launch_state_for_tests(shared, channel)
            .await
            .unwrap()
            .0,
        None
    );
    let snapshot = format!("{key}-scheduled");
    insert_selector(&harness, &snapshot, "scheduled_snapshot").await;
    clear_selector(&harness, &snapshot).await;
    assert_eq!(
        resume_launch_state_for_tests(shared, other)
            .await
            .unwrap()
            .0
            .as_deref(),
        Some(super::SESSION_UUID)
    );
    clear_selector(&harness, &key).await;
    let replacement = "48740000-0000-4000-8000-000000000003";
    rebind_channel_session(
        shared,
        channel,
        harness.root.path().to_str().unwrap(),
        replacement,
    )
    .await;
    clear_selector(&harness, &key).await;
    assert_eq!(
        resume_launch_state_for_tests(shared, channel)
            .await
            .unwrap()
            .0
            .as_deref(),
        Some(replacement)
    );
    pool.close().await;
    drop(database);
}

async fn clear_selector(harness: &RelayE2eHarness, key: &str) {
    use crate::services::discord::health::HealthRegistry;
    use std::sync::Arc;
    let shared = &harness.shared;
    let pool = shared.pg_pool.clone().unwrap();
    let provider = &harness.data.provider;
    let registry = Arc::new(HealthRegistry::new());
    registry
        .register(provider.as_str().into(), shared.clone())
        .await;
    let app = crate::server::routes::cancel_route_test_app(
        Default::default(),
        Some(pool.clone()),
        Some(registry),
        "e2e",
    );
    let (status, body) = crate::server::routes::cancel_route_test_post(
        &app,
        "/dispatched-sessions/clear-session-id",
        &[("content-type", "application/json")],
        &serde_json::json!({"session_key": key}).to_string(),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(body["cleared"], 1);
    assert!(sqlx::query_scalar::<_, bool>("SELECT claude_session_id IS NULL AND raw_provider_session_id IS NULL FROM sessions WHERE session_key=$1")
            .bind(key).fetch_one(&pool).await.unwrap());
}

async fn insert_selector(harness: &RelayE2eHarness, key: &str, kind: &str) {
    sqlx::query("INSERT INTO sessions (session_key, provider, identity_kind, discord_token_hash, channel_id, claude_session_id, raw_provider_session_id)
                 VALUES ($1, 'antigravity', $2, $3, $4, $5, $5)")
        .bind(key).bind(kind).bind(&harness.shared.token_hash).bind(harness.channel_id.get().to_string()).bind(super::SESSION_UUID)
        .execute(harness.shared.pg_pool.as_ref().unwrap()).await.unwrap();
}

async fn agy_with_storage() -> (RelayE2eHarness, crate::db::test_postgres_db::TestPostgresDb) {
    let mut database = None;
    let harness = Box::pin(RelayE2eHarness::start_inner(
        ProviderStub::AgyStorage,
        false,
        async {
            let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
            let pool = fixture.connect_and_migrate().await;
            database = Some(fixture);
            Some(pool)
        },
        true,
    ))
    .await;
    harness.cache_relay_transport();
    (harness, database.unwrap())
}
