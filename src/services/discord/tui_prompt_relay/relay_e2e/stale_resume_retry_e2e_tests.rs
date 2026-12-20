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
async fn inline_media_stale_resume_retry_hands_off_text_and_answers_once() {
    let name = concat!(
        module_path!(),
        "::inline_media_stale_resume_retry_hands_off_text_and_answers_once"
    );
    if !crate::services::tui_o::cutover::test_override::in_empty_list_process(name) {
        return;
    }
    let (harness, database) = agy_with_storage().await;
    harness.answer_placeholders_immediately();
    harness.seed_channel_history(&[(A_MESSAGE_ID, "previous-text-9367", false)]);
    harness
        .deliver_user_message(B_MESSAGE_ID, "current-text-9367")
        .await
        .unwrap();
    let answered = super::wait_until(Duration::from_secs(15), {
        let messages = harness.mock.messages.clone();
        move || {
            let messages = messages.clone();
            Box::pin(async move {
                messages.lock().unwrap().values().any(|message| {
                    message.reply_to == Some(B_MESSAGE_ID)
                        && message.content.lines().last() == Some("ok")
                })
            })
        }
    })
    .await;
    let inputs = harness.provider_inputs();
    assert!(
        inputs.first().is_some_and(
            |input| input.contains("--conversation") && input.contains(super::SESSION_UUID)
        ),
        "{inputs:?}"
    );
    assert!(answered, "{:?}", harness.messages());
    assert!(
        !harness
            .wait_for_placeholder_posts(3, Duration::from_secs(3))
            .await
    );
    assert_eq!(inputs.len(), 2);
    assert!(!inputs[1].contains("--conversation"));
    assert!(
        inputs[1].contains("previous-text-9367") && inputs[1].contains("current-text-9367"),
        "{inputs:?}"
    );
    let messages = harness.messages();
    assert_eq!(
        messages
            .iter()
            .filter(|(_, body)| body == RECOVERY_NOTICE)
            .count(),
        1
    );
    let answers: Vec<_> = messages
        .iter()
        .flat_map(|(reply, body)| {
            body.lines()
                .filter(|line| *line == "ok")
                .map(move |_| *reply)
        })
        .collect();
    assert_eq!(answers, [Some(B_MESSAGE_ID)], "{messages:?}");
    harness.shared.pg_pool.as_ref().unwrap().close().await;
    drop(database);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dispatched_sessions_inline_media_clear_invalidates_only_matching_selector_pg() {
    use crate::services::agy_acp::lifecycle_tests::{acp_turn, log};
    use crate::services::discord::{
        adk_session, rebind_channel_session, resume_launch_state_for_tests,
    };
    use crate::services::provider::CancelToken;
    use crate::test_support::wait::{WAIT_CAP, join_within};
    use std::sync::Arc;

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
            provider,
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
    let prompt = || {
        let dir = harness.root.path();
        let run = acp_turn(channel.get(), dir, "selector", Arc::new(CancelToken::new()));
        let (result, messages) = join_within(run, WAIT_CAP);
        result.unwrap();
        assert!(
            messages.iter().any(|event| event.contains("hello")),
            "{messages:?}"
        );
        log(dir, "selector")
            .lines()
            .rev()
            .find_map(|frame| {
                let frame: serde_json::Value = serde_json::from_str(frame).unwrap();
                (frame["method"] == "session/prompt")
                    .then(|| frame["params"]["sessionId"].as_str().unwrap().to_owned())
            })
            .unwrap()
    };
    let previous = prompt();
    clear_selector(&harness, &key).await;
    let fresh = prompt();
    assert_ne!(previous, fresh);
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
    assert_eq!(prompt(), fresh);
    assert_eq!(
        resume_launch_state_for_tests(shared, other)
            .await
            .unwrap()
            .0
            .as_deref(),
        Some(super::SESSION_UUID)
    );
    clear_selector(&harness, &key).await;
    let renewed = prompt();
    assert_ne!(renewed, fresh);
    let replacement = "48740000-0000-4000-8000-000000000003";
    rebind_channel_session(
        shared,
        provider,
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
    assert_eq!(prompt(), renewed);
    pool.close().await;
    drop(database);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn inline_media_stale_resume_retry_preserves_ordinary_selectors_and_stops_at_one_retry() {
    let name = concat!(
        module_path!(),
        "::inline_media_stale_resume_retry_preserves_ordinary_selectors_and_stops_at_one_retry"
    );
    if !crate::services::tui_o::cutover::test_override::in_empty_list_process(name) {
        return;
    }
    let harness = RelayE2eHarness::start_with_provider(ProviderStub::AgyBudget).await;
    harness.cache_relay_transport();
    harness.answer_placeholders_immediately();
    let mut completions = harness.subscribe_completions();
    for (index, text) in ["single-9367", "denied-9367", "server-9367", "repeat-9367"]
        .into_iter()
        .enumerate()
    {
        harness
            .deliver_user_message(B_MESSAGE_ID + index as u64, text)
            .await
            .unwrap();
        let expected = if index == 3 { 5 } else { index + 1 };
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let event = completions.recv().await.unwrap();
                if event.queue_is_eligible() && harness.provider_starts() >= expected {
                    break;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{text}: {:?}", harness.messages()));
        let selector = crate::services::discord::resume_launch_state_for_tests(
            &harness.shared,
            harness.channel_id,
        )
        .await
        .unwrap()
        .0;
        assert_eq!(
            selector.as_deref(),
            (index < 3).then_some(super::SESSION_UUID),
            "{text}"
        );
    }
    assert!(
        !harness
            .wait_for_placeholder_posts(6, Duration::from_secs(3))
            .await
    );
    let inputs = harness.provider_inputs();
    assert_eq!(inputs.len(), 5);
    assert!(
        inputs[..4]
            .iter()
            .all(|input| input.contains("--conversation"))
    );
    assert!(!inputs[4].contains("--conversation"));
    let messages = harness.messages();
    assert_eq!(
        messages
            .iter()
            .filter(|(_, body)| body == RECOVERY_NOTICE)
            .count(),
        1
    );
    assert_eq!(
        messages
            .iter()
            .filter(|(_, body)| body.contains("exceeds remaining inline media budget"))
            .count(),
        1,
        "{messages:?}"
    );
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn inline_media_clear_during_headless_turn_keeps_transcript_without_resume_pg() {
    use crate::services::discord::{adk_session, resume_launch_state_for_tests};
    use crate::test_support::wait::{WAIT_CAP, await_within};
    let name = concat!(
        module_path!(),
        "::inline_media_clear_during_headless_turn_keeps_transcript_without_resume_pg"
    );
    if !crate::services::tui_o::cutover::test_override::in_empty_list_process(name) {
        return;
    }
    let (harness, database) = agy_with_storage().await;
    let shared = &harness.shared;
    let pool = shared.pg_pool.as_ref().unwrap();
    let channel = harness.channel_id;
    crate::services::discord::auto_restore_session_force(shared, channel, &harness.ctx).await;
    let key = adk_session::turn_session_key(shared, channel, &harness.data.provider)
        .await
        .expect("named channel has a session key");
    insert_selector(&harness, &key, "discord_channel").await;
    harness.answer_placeholders_immediately();
    let listener =
        tokio::net::UnixListener::bind(harness.root.path().join("claude-stub.sock")).unwrap();
    let mut completed = harness.subscribe_completions();
    let mut finished = async |text: &'static str| {
        loop {
            let event = await_within(completed.recv(), WAIT_CAP).await.unwrap();
            if event.channel_id == channel && event.queue_is_eligible() {
                break;
            }
        }
        super::wait_until(WAIT_CAP, || {
            let pool = pool.clone();
            Box::pin(async move {
                sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM session_transcripts WHERE channel_id=$1 AND strpos(user_message,$2)>0 AND assistant_message LIKE '%ok%')")
                    .bind(channel.get().to_string()).bind(text).fetch_one(&pool).await.unwrap()
            })
        }).await
    };
    let intake = harness.spawn_user_message(A_MESSAGE_ID, "inflight-9367");
    let (hold, _) = await_within(listener.accept(), WAIT_CAP).await.unwrap();
    clear_selector(&harness, &key).await;
    drop(hold);
    await_within(intake, WAIT_CAP).await.unwrap().unwrap();
    let transcript = await_within(finished("inflight-9367"), WAIT_CAP).await;
    let memory = resume_launch_state_for_tests(shared, channel)
        .await
        .unwrap()
        .0;
    let cleared = sqlx::query_scalar::<_, bool>("SELECT claude_session_id IS NULL AND raw_provider_session_id IS NULL FROM sessions WHERE session_key=$1")
        .bind(&key).fetch_one(pool).await.unwrap();
    assert_eq!(
        (memory, cleared, transcript),
        (None, true, true),
        "{:?} {:?}",
        harness.messages(),
        harness.unhandled_requests()
    );
    harness
        .deliver_user_message(B_MESSAGE_ID, "next-9367")
        .await
        .unwrap();
    assert!(await_within(finished("next-9367"), WAIT_CAP).await);
    let inputs = harness.provider_inputs();
    assert!(
        inputs[1].contains("next-9367") && !inputs[1].contains("--conversation"),
        "{inputs:?}"
    );
    let stored = sqlx::query_as::<_, (Option<String>, Option<String>)>(
        "SELECT claude_session_id, raw_provider_session_id FROM sessions WHERE session_key=$1",
    )
    .bind(&key)
    .fetch_one(pool)
    .await
    .unwrap();
    let fresh = "48740000-0000-4000-8000-000000000002";
    assert_eq!(
        (stored.0.as_deref(), stored.1.as_deref()),
        (Some(fresh), Some(fresh))
    );
    pool.close().await;
    drop(database);
}

async fn agy_with_storage() -> (RelayE2eHarness, crate::db::test_postgres_db::TestPostgresDb) {
    let mut database = None;
    let harness = Box::pin(RelayE2eHarness::start_inner(
        ProviderStub::AgyBudget,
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
