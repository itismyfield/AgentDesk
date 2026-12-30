use super::*;
use crate::services::chat::finish::execution_context::ExecutionContext;
use crate::services::chat::input::start::turn_context::TurnContext;
use crate::services::chat::local_api::with_scoped_for_tests;
use crate::services::chat::make_shared_data_for_tests_with_storage;
use crate::services::turn_orchestrator::retry_prompt_codec::Preludes;
use crate::services::turn_orchestrator::{read_channel_queue, test_support::admit_v2_fixture};
use std::sync::Arc;

fn queued(context: Option<String>, text: &str) -> Intervention {
    build_race_requeued_intervention(
        UserId::new(77),
        MessageId::new(731_401),
        text,
        true,
        context,
        false,
        false,
        Vec::new(),
    )
}

#[tokio::test(flavor = "current_thread")]
async fn a_borrowed_reminder_survives_six_requeues_and_a_disk_restart_pg() {
    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::set_agentdesk_root_for_test(root.path());
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "prelude_seven",
        "prelude borrowing and durable handback",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    let shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(731_400);
    let raw = "quoted\r\n[WIP 리마인더] is user text\n";
    let body = "original user input\r\nwith exact bytes";
    turn_end_wip_warning::store(Some(&pool), &provider, channel.get(), "dirty")
        .await
        .unwrap();

    let local = db.connect_and_migrate_with_max_connections(1).await;
    sqlx::query(
        "CREATE TEMP TABLE kv_meta AS
         SELECT key, setting_name, scope_key, 'local:' || value AS value, expires_at
         FROM public.kv_meta",
    )
    .execute(&local)
    .await
    .unwrap();
    for (explicit, scoped) in [(Some(local.clone()), pool.clone()), (None, local.clone())] {
        let source = make_shared_data_for_tests_with_storage(explicit);
        let prepared = with_scoped_for_tests(
            0,
            Some(scoped),
            prepare(&source, &provider, channel, RetryPromptContext::raw(None)),
        )
        .await;
        assert_eq!(
            prepared.rendered.as_deref(),
            Some("[WIP 리마인더 — 이전 턴 종료 시 커밋되지 않은 변경사항 감지]\n\nlocal:dirty"),
            "use the existing PG connection (explicit={})",
            source.pg_pool.is_some()
        );
    }
    local.close().await;
    {
        let _expired =
            crate::utils::bridge_deadline::ScopedBridgeDeadline::install(std::time::Instant::now());
        let prepared = prepare(&shared, &provider, channel, RetryPromptContext::raw(None)).await;
        assert_eq!(prepared.rendered, None);
    }

    let mut context = RetryPromptContext::raw(Some(raw.into()));
    let expected = "[WIP 리마인더 — 이전 턴 종료 시 커밋되지 않은 변경사항 감지]\n\ndirty\n\nquoted\r\n[WIP 리마인더] is user text\n";
    for attempt in 0..7 {
        let prepared = prepare(&shared, &provider, channel, context).await;
        assert_eq!(
            prepared.rendered.as_deref(),
            Some(expected),
            "SEVEN_ATTEMPTS_PROMPT_BYTES attempt={attempt}"
        );
        assert_eq!(prepared.context.raw.as_deref(), Some(raw));
        let prompt = TurnContext {
            uploads: &[],
            trigger: None,
            reply: prepared.rendered.as_deref(),
            recent: None,
            knowledge: None,
            author_name: "Alice",
            author_id: UserId::new(77),
            user_input: body.into(),
        }
        .build();
        let expected_prompt = format!(
            "{}\n\n[User: Alice (ID: 77)]\noriginal user input\nwith exact bytes",
            expected.replace("\r\n", "\n")
        );
        assert_eq!(
            prompt.as_bytes(),
            expected_prompt.as_bytes(),
            "ACTUAL_PROVIDER_PROMPT_BYTE_CONTRACT attempt={attempt}"
        );
        assert_eq!(
            store::peek(
                Some(&pool),
                &turn_end_wip_warning::stash_scope(&provider, channel.get()),
                None,
            )
            .await
            .as_deref(),
            Some("dirty"),
            "BORROWED_STASH_KEEPS_ITS_OWNER attempt={attempt}"
        );
        let requeued = if attempt % 2 == 0 {
            prepared.context.requeue()
        } else {
            let mut state =
                ExecutionContext::new(provider.clone(), channel.get(), 77, 731_401, body.into());
            state.followup_reply_context = prepared.context.encode();
            let stored = state.stored()["followup_reply_context"].clone();
            let restored: Option<String> = serde_json::from_value(stored).unwrap();
            let snapshot = RetryPromptContext::restore(restored.clone());
            assert_eq!(
                snapshot.raw.as_deref(),
                Some(raw),
                "EXECUTION_STORES_RAW_NOT_RENDERED"
            );
            assert_eq!(snapshot.selected.wip.as_deref(), Some("dirty"));
            restored
        };
        let item = queued(requeued, body);
        let mut queue_shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
        let token = format!("prelude-tests-{attempt}");
        Arc::get_mut(&mut queue_shared)
            .unwrap()
            .set_token_hash_for_test(&token);
        let persistence = queue_shared.queue_persistence_context(&provider);
        admit_v2_fixture(&queue_shared.mailbox(channel), channel, item, &persistence)
            .await
            .unwrap();
        drop(queue_shared);
        let restored = read_channel_queue(&provider, &token, channel)
            .unwrap()
            .unwrap()
            .into_items();
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].text, body);
        context = ingress(restored[0].reply_context.clone(), true, false);
    }
    let context = prepare(&shared, &provider, channel, context).await.context;
    assert_ne!(context.selected, Preludes::default());
    let warning = context.selected.wip.as_deref().unwrap();
    turn_end_wip_warning::consume(Some(&pool), &provider, channel.get(), warning)
        .await
        .unwrap();
    assert_eq!(
        store::peek(
            Some(&pool),
            &turn_end_wip_warning::stash_scope(&provider, channel.get()),
            None,
        )
        .await,
        None
    );
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn antigravity_switch_prepares_unread_channel_history_pg() {
    for config_change in [false, true] {
        unread_after_switch(config_change).await;
    }
}

#[tokio::test]
async fn a_clear_takes_precedence_over_a_cached_selector() {
    let shared = make_shared_data_for_tests_with_storage(None);
    let channel = ChannelId::new(8452);
    let mut id = Some("cleared-native".to_string());
    let mut loaded = true;
    let mut reason = "cached";
    let state = session_preparation::Restore {
        selector_generation: None,
        session_id: &mut id,
        memento_context_loaded: &mut loaded,
        reason: &mut reason,
        cleared: true,
        session_key: None,
        tmux: None,
    };
    session_preparation::restore(&shared, &ProviderKind::Claude, channel, state).await;
    assert_eq!(
        (id, loaded, reason),
        (None, false, "session_cleared_by_user")
    );
}

#[tokio::test]
async fn a_thread_starter_must_follow_both_clear_boundaries_pg() -> anyhow::Result<()> {
    use crate::db::session_transcripts::{
        clear_fence_pg_tests::CLEARED, record_recent_context_boundary,
    };
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let pg = Some(&pool);
    let parent = ChannelId::new(8452);
    let thread = ChannelId::new(8453);
    let sibling = ChannelId::new(8454);
    assert!(thread_starter_visible(pg, parent, thread).await);
    record_recent_context_boundary(pg, "8453", &CLEARED).await?;
    assert!(!thread_starter_visible(pg, parent, thread).await);
    assert!(thread_starter_visible(pg, parent, sibling).await);
    record_recent_context_boundary(pg, "8452", &CLEARED).await?;
    assert!(!thread_starter_visible(pg, parent, sibling).await);
    pool.close().await;
    db.drop().await;
    Ok(())
}

#[cfg(unix)]
async fn unread_after_switch(config_change: bool) {
    use crate::db::agents::{
        channel_ai, channel_snapshot, finish_switch, resolve_channel_ai, visible,
    };
    use crate::db::session_transcripts::{
        clear_fence_pg_tests::CLEARED, record_recent_context_boundary,
    };
    use crate::domain::provider::ProviderKind::{Antigravity, Claude};
    use crate::services::chat::{
        ready_gateway_for_test, terminal::relay_e2e::discord_mock as mock,
    };
    let root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let data = Arc::get_mut(&mut shared).unwrap();
    data.provider = Antigravity;
    data.settings.get_mut().provider = Antigravity;
    let id = mock::CHANNEL_ID;
    let channel = ChannelId::new(id);
    if config_change {
        record_recent_context_boundary(Some(&pool), &id.to_string(), &CLEARED)
            .await
            .unwrap();
    }
    let first_id =
        (chrono::Utc::now().timestamp_millis() as u64 + 60_000 - 1_420_070_400_000) << 22;
    let state = mock::DiscordMockState::new();
    state.seed_history_message(mock::history_message_json(id - 5, "cleared-walnut", true));
    state.seed_history_message(mock::history_message_json(
        first_id + 1,
        "unread-apricot",
        true,
    ));
    let (proxy, gateway, server) = mock::start(state).await;
    ready_gateway_for_test(&shared, mock::serenity_context(proxy, gateway).await);
    if config_change {
        channel_ai(&pool, id, id, &Claude, None).await.unwrap();
        resolve_channel_ai(&pool, id, id, &Claude, None, Some(first_id + 5))
            .await
            .unwrap();
        let floor = channel_snapshot(&pool, id).await.unwrap()["floor"]
            .as_u64()
            .unwrap();
        assert!(floor > id && floor < first_id);
    }
    resolve_channel_ai(&pool, id, id, &Claude, None, Some(first_id))
        .await
        .unwrap();
    if !config_change {
        assert_eq!(
            channel_snapshot(&pool, id).await.unwrap()["floor"],
            first_id - 1
        );
    }
    let first = crate::services::chat::prompt::ChannelRecentContextManifestInput::unread(
        Some(&pool),
        Claude.as_str(),
        None,
        channel,
        None,
        (first_id, &[]),
        crate::services::chat::actions::text_command_match::is_text_command,
    )
    .await
    .unwrap();
    if config_change {
        assert!(first.unwrap().rendered_context.is_empty());
    } else {
        assert!(first.is_none());
    }
    visible(&pool, id, Claude.as_str(), &[first_id], None)
        .await
        .unwrap();
    let first = channel_snapshot(&pool, id).await.unwrap();
    assert_eq!(first["consumed"], first_id);
    assert_eq!(first["read"][Claude.as_str()]["seen"], first_id);
    visible(
        &pool,
        id,
        Claude.as_str(),
        &[first_id + 1],
        Some(mock::BOT_ID),
    )
    .await
    .unwrap();
    if config_change {
        use crate::db::agents::{AgentDefinition, insert_agent_channels_for_tests};
        insert_agent_channels_for_tests(&pool, "switch", Some(&id.to_string()), "claude").await;
        let agent = AgentDefinition {
            id: "switch",
            name: "Switch",
            name_ko: None,
            provider: Antigravity.as_str(),
            avatar_emoji: None,
            channel: Some(id.to_string()),
            preferred_intake_node_labels: None,
        };
        crate::db::postgres::sync_agents_from_config_pg(&pool, &[agent])
            .await
            .unwrap();
    } else {
        channel_ai(&pool, id, id, &Claude, Some(&Antigravity))
            .await
            .unwrap();
    }
    assert_eq!(
        crate::db::agents::channel_selection(&pool, id)
            .await
            .unwrap(),
        Some((Antigravity, Some(Claude)))
    );
    finish_switch(&pool, id, &Claude, &Antigravity)
        .await
        .unwrap();
    assert_eq!(
        resolve_channel_ai(&pool, id, id, &Claude, None, Some(first_id + 2))
            .await
            .unwrap(),
        Antigravity
    );
    if config_change {
        resolve_channel_ai(&pool, id, id, &Claude, None, Some(id - 10))
            .await
            .unwrap();
    }
    let io = shared.turn_io().unwrap();
    let session = Selection::settle(
        (&io, &shared, &Antigravity),
        (channel, None),
        ThreadStart::default(),
        (None, false, root.path().display().to_string()),
        "new",
        None,
    )
    .await;
    let message = MessageId::new(first_id + 2);
    let profiles = PromptProfiles::for_intake(session.dispatch, message, true);
    let mut start = TurnStart {
        io: &io,
        cache: None,
        shared: &shared,
        token: "test-token",
        provider: &Antigravity,
        channel,
        author: (UserId::new(7), "member"),
        text: "continue",
        role: None,
        memory_scope: channel,
        parent: None,
        allowed_tools: vec![],
        channel_input: ChannelInput::new(&shared, channel, Vec::new(), false),
        session,
        cancel: Arc::new(CancelToken::new()),
        owner: None,
        recorded: None,
        headless: false,
        compact: false,
        opening: false,
    };
    let turn = ExecutionContext::new(Antigravity, id, 7, message.get(), start.text.into());
    let prompt = PromptContext {
        trigger: None,
        reply: None,
        thread_starter: false,
        profiles,
    };
    let result = Box::pin(start.prepare(prompt, turn, None)).await;
    match result {
        Ok(prepared) => {
            assert!(
                prepared.prompt.contains("unread-apricot")
                    || prepared.system.contains("unread-apricot")
            );
            assert!(
                !prepared.prompt.contains("cleared-walnut")
                    && !prepared.system.contains("cleared-walnut")
            );
        }
        Err(Unprepared::Rejected(reason)) => panic!("short handoff rejected: {reason}"),
        Err(Unprepared::Retry(reason)) => panic!("history failed: {reason}"),
    }
    visible(
        &pool,
        id,
        Claude.as_str(),
        &[first_id + 3],
        Some(mock::BOT_ID),
    )
    .await
    .unwrap();
    visible(&pool, id, Antigravity.as_str(), &[message.get()], None)
        .await
        .unwrap();
    let snapshot = channel_snapshot(&pool, id).await.unwrap();
    if config_change {
        let floor = snapshot["floor"].as_u64().unwrap();
        assert!(floor > id && floor < first_id);
        assert_eq!(snapshot["floor_from_input"], false);
    } else {
        assert_eq!(snapshot["floor"], first_id - 1);
    }
    assert_eq!(snapshot["read"][Antigravity.as_str()]["from"], first_id + 2);
    server.abort();
    pool.close().await;
    db.drop().await;
}
