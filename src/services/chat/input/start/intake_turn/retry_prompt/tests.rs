use super::*;
use crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
use crate::services::chat::finish::execution_context::ExecutionContext;
use crate::services::chat::input::start::turn_context::TurnContext;
use crate::services::chat::local_api::with_scoped_for_tests;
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
        unread_after_switch(config_change).await.unwrap();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn returning_claude_and_codex_receive_the_other_ais_recorded_requests_pg()
-> anyhow::Result<()> {
    use crate::db::{
        agents::{channel_ai, finish_switch, resolve_channel_ai, visible},
        turns::{TerminalOutcome, TurnReceipt, discord_turn_id, record_turn_receipt},
    };
    use crate::domain::provider::ProviderKind::{Claude, Codex};
    use crate::services::chat::{
        actions::text_command_match::is_text_command,
        prompt::ChannelRecentContextManifestInput as History,
        terminal::relay_e2e::discord_mock as mock,
    };
    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _switch = crate::config_live_reload::enable_channel_ai_switch_for_test();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let id = mock::CHANNEL_ID;
    let state = mock::DiscordMockState::new();
    let (proxy, gateway, server) = mock::start(state.clone()).await;
    let ctx = mock::serenity_context(proxy, gateway).await;
    let post = |n, author: u64, text, reply_to: Option<u64>| {
        let mut msg = mock::history_message_json(n, text, true);
        msg["author"]["id"] = author.to_string().into();
        if let Some(target) = reply_to {
            msg["message_reference"] = serde_json::json!({
                "type":0, "channel_id":id.to_string(), "message_id":target.to_string()
            });
        }
        state.seed_history_message(msg);
    };
    let turns = [
        (Claude, "remember amber", "amber"),
        (Codex, "add jade", "amber jade"),
        (Claude, "recite jade", "jade"),
        (
            Claude,
            "parcel A 배송 예외 TSV-A\narchive/a 금지\n검수자 A 대조 전 전송 금지",
            "SA",
        ),
        (
            Claude,
            "parcel A 정정 서부만. 검수 원장 채택",
            "원장 A, 실패 A, 다음 A",
        ),
        (Codex, "recall parcel A", "회수한 원장 A, 실패 A, 다음 A"),
        (
            Codex,
            "parcel B 배송 예외 TSV-B\narchive/b 금지\n검수자 B 대조 전 전송 금지",
            "SB",
        ),
        (
            Codex,
            "parcel B 정정 동부만. 배송 원장 채택",
            "원장 B, 실패 B, 다음 B",
        ),
        (Claude, "recall parcel B", "done"),
    ];
    let mut prompts = Vec::new();
    for (i, (ai, request, answer)) in turns.iter().enumerate() {
        let n = id + 3 * i as u64;
        if i == 0 {
            resolve_channel_ai(&pool, id, id, ai, None, Some(n)).await?;
        } else if turns[i - 1].0 != *ai {
            let old = &turns[i - 1].0;
            channel_ai(&pool, id, id, old, Some(ai)).await?;
            finish_switch(&pool, id, old, ai).await?;
        }
        let p = ai.as_str();
        let session = turns[..i].iter().any(|t| &t.0 == ai).then_some(p);
        let (_, history) = History::unread(
            Some(&pool),
            p,
            Some(ctx.http.as_ref()),
            ChannelId::new(id),
            session,
            (n, &[]),
            is_text_command,
        )
        .await?;
        prompts.push(
            TurnContext {
                uploads: &[],
                trigger: None,
                reply: None,
                recent: history.as_ref(),
                knowledge: None,
                author_name: "driver",
                author_id: mock::USER_ID.into(),
                user_input: (*request).into(),
            }
            .build(),
        );
        post(n, mock::USER_ID, request, None);
        post(n + 1, mock::USER_ID, "unrecorded bot post", None);
        let receipt = TurnReceipt {
            turn_id: &discord_turn_id(id, n),
            channel_id: &id.to_string(),
            provider: p,
            agent_id: None,
            session_key: None,
            started_at: None,
            consumed_origin_ids: &[],
            outcome: TerminalOutcome::Completed,
            confirmed_at: chrono::Utc::now(),
        };
        record_turn_receipt(&pool, &receipt).await?;
        visible(&pool, id, p, &[n], None).await?;
        let bot = if ai == &Claude {
            mock::BOT_ID
        } else {
            mock::BOT_ID + 1
        };
        post(n + 2, bot, answer, Some(n));
        visible(&pool, id, p, &[n + 2], Some(bot)).await?;
    }
    server.abort();
    pool.close().await;
    db.drop().await;
    for i in [5, 8] {
        let prompt = &prompts[i];
        let (ai, initial, _) = &turns[i - 2];
        for line in initial.lines().chain(turns[i - 1].1.lines()) {
            assert_eq!(prompt.matches(line).count(), 1, "{prompt}");
        }
        let revision = id + 3 * (i as u64 - 1);
        assert!(prompt.contains(&format!("> AI({}) #{revision}에 대한 답글", ai.as_str())));
        assert!(prompt.contains("> 사용자 입력(봇 경유) "));
        assert!(prompt.contains(turns[i - 1].2));
        assert!(prompt.ends_with(turns[i].1));
        assert!(!prompt.contains("unrecorded bot post"));
    }
    assert!(prompts[8].contains(turns[5].2));
    assert!(!prompts[6].contains("TSV-A") && !prompts[8].contains("TSV-A"));
    Ok(())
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

#[cfg(unix)]
async fn unread_after_switch(config_change: bool) -> anyhow::Result<()> {
    use crate::db::agents::{
        channel_ai, channel_snapshot, finish_switch, resolve_channel_ai, visible,
    };
    use crate::db::session_transcripts::{
        clear_fence_pg_tests::CLEARED, record_recent_context_boundary,
    };
    use crate::domain::provider::ProviderKind::{Antigravity, Claude};
    use crate::services::chat::{
        actions::text_command_match::is_text_command,
        prompt::ChannelRecentContextManifestInput as History, ready_gateway_for_test,
        terminal::relay_e2e::discord_mock as mock,
    };
    let root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let _switch = crate::config_live_reload::enable_channel_ai_switch_for_test();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let data = Arc::get_mut(&mut shared).unwrap();
    data.provider = Antigravity;
    data.settings.get_mut().provider = Antigravity;
    let id = mock::CHANNEL_ID;
    let channel = ChannelId::new(id);
    if config_change {
        record_recent_context_boundary(Some(&pool), &id.to_string(), &CLEARED).await?;
    }
    let first_id =
        (chrono::Utc::now().timestamp_millis() as u64 + 60_000 - 1_420_070_400_000) << 22;
    let state = mock::DiscordMockState::new();
    let seed = |n, body| state.seed_history_message(mock::history_message_json(n, body, true));
    seed(id - 5, "cleared-walnut");
    seed(first_id + 1, "unread-apricot");
    let (proxy, gateway, server) = mock::start(state).await;
    ready_gateway_for_test(&shared, mock::serenity_context(proxy, gateway).await);
    let claude = Claude;
    let resolve = |n| resolve_channel_ai(&pool, id, id, &claude, None, Some(n));
    let snapshot = || channel_snapshot(&pool, id);
    if config_change {
        channel_ai(&pool, id, id, &Claude, None).await?;
        resolve(first_id + 5).await?;
        let floor = snapshot().await?["floor"].as_u64().unwrap();
        assert!(floor > id && floor < first_id);
    }
    resolve(first_id).await?;
    if !config_change {
        assert_eq!(snapshot().await?["floor"], first_id - 1);
    }
    let pg = Some(&pool);
    let p = claude.as_str();
    let msg = (first_id, &[][..]);
    let first = History::unread(pg, p, None, channel, None, msg, is_text_command);
    assert_eq!(first.await?, (config_change, None));
    if config_change {
        assert_eq!(snapshot().await?["floor_from_input"], first_id);
    }
    visible(&pool, id, p, &[first_id], None).await?;
    let first = snapshot().await?;
    assert_eq!(first["consumed"], first_id);
    assert_eq!(first["read"][p]["seen"], first_id);
    let bot = Some(mock::BOT_ID);
    visible(&pool, id, p, &[first_id + 1], bot).await?;
    if config_change {
        use crate::db::agents::{AgentDefinition, insert_agent_channels_for_tests};
        insert_agent_channels_for_tests(&pool, "switch", Some(&id.to_string()), None).await;
        let agent = AgentDefinition {
            id: "switch",
            name: "Switch",
            name_ko: None,
            provider: Antigravity.as_str(),
            avatar_emoji: None,
            channels: Default::default(),
            provider_channels: serde_json::json!({"antigravity":id.to_string()}),
            preferred_intake_node_labels: None,
        };
        crate::db::postgres::sync_agents_from_config_pg(&pool, &[agent])
            .await
            .unwrap();
    } else {
        channel_ai(&pool, id, id, &Claude, Some(&Antigravity)).await?;
    }
    let selected = crate::db::agents::channel_selection(&pool, id).await?;
    assert_eq!(selected, Some((Antigravity, Some(Claude))));
    finish_switch(&pool, id, &Claude, &Antigravity).await?;
    assert_eq!(resolve(first_id + 2).await?, Antigravity);
    if config_change {
        resolve(id - 10).await?;
    }
    let io = shared.turn_io(channel).unwrap();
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
        discord_human: false,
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
    visible(&pool, id, p, &[first_id + 3], bot).await?;
    visible(&pool, id, Antigravity.as_str(), &[message.get()], None).await?;
    let snapshot = snapshot().await?;
    if config_change {
        let floor = snapshot["floor"].as_u64().unwrap();
        assert!(floor > id && floor < first_id);
        assert_eq!(snapshot["floor_from_input"], first_id);
    } else {
        assert_eq!(snapshot["floor"], first_id - 1);
    }
    assert_eq!(snapshot["read"][Antigravity.as_str()]["from"], first_id + 2);
    server.abort();
    pool.close().await;
    db.drop().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn slash_command_first_turn_defers_unread_delta_and_arms_late_resume_fallback_pg()
-> anyhow::Result<()> {
    use crate::db::agents::{
        channel_ai, channel_snapshot, finish_switch, resolve_channel_ai, update_channel, visible,
    };
    use crate::domain::provider::ProviderKind::{Claude, Codex};
    use crate::services::chat::{
        actions::text_command_match::is_text_command,
        prompt::ChannelRecentContextManifestInput as History, ready_gateway_for_test,
        terminal::relay_e2e::discord_mock as mock,
    };
    use crate::services::tui_prompt_control::is_slash_command_input;

    assert!(is_slash_command_input("/review src/a.rs"));
    assert!(!is_slash_command_input("/tmp/file.log check"));
    let root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let _switch = crate::config_live_reload::enable_channel_ai_switch_for_test();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let data = Arc::get_mut(&mut shared).unwrap();
    data.provider = Claude;
    data.settings.get_mut().provider = Claude;
    let id = mock::CHANNEL_ID;
    let channel = ChannelId::new(id);
    let m1 = id + 10;
    let state = mock::DiscordMockState::new();
    let seed = |n, author: u64, body, reply_to: Option<u64>| {
        let mut msg = mock::history_message_json(n, body, true);
        msg["author"]["id"] = author.to_string().into();
        if let Some(target) = reply_to {
            msg["message_reference"] = serde_json::json!({
                "type": 0,
                "channel_id": id.to_string(),
                "message_id": target.to_string(),
            });
        }
        state.seed_history_message(msg);
    };
    seed(m1 + 1, mock::BOT_ID, "claude-prior-amber", Some(m1));
    seed(m1 + 3, mock::BOT_ID + 1, "codex-delta-quartz", Some(m1 + 2));
    let (proxy, gateway, server) = mock::start(state).await;
    ready_gateway_for_test(&shared, mock::serenity_context(proxy, gateway).await);

    resolve_channel_ai(&pool, id, id, &Claude, None, Some(m1)).await?;
    History::unread(
        Some(&pool),
        "claude",
        None,
        channel,
        Some("claude-live"),
        (m1, &[]),
        is_text_command,
    )
    .await?;
    visible(&pool, id, "claude", &[m1], None).await?;
    visible(&pool, id, "claude", &[m1 + 1], Some(mock::BOT_ID)).await?;
    sqlx::query(
        "INSERT INTO session_transcripts (turn_id, channel_id, user_message, assistant_message)
         VALUES ($1, $2, 'prior-claude-q', 'prior-claude-a')",
    )
    .bind(format!("discord:{id}:{m1}"))
    .bind(id.to_string())
    .execute(&pool)
    .await?;

    channel_ai(&pool, id, id, &Claude, Some(&Codex)).await?;
    finish_switch(&pool, id, &Claude, &Codex).await?;
    visible(&pool, id, "codex", &[m1 + 2], None).await?;
    visible(&pool, id, "codex", &[m1 + 3], Some(mock::BOT_ID + 1)).await?;
    channel_ai(&pool, id, id, &Codex, Some(&Claude)).await?;
    finish_switch(&pool, id, &Codex, &Claude).await?;
    update_channel(&pool, id, |s| {
        s["read"]["claude"]["from"] = serde_json::Value::Null
    })
    .await?;

    let io = shared.turn_io(channel).unwrap();
    let run_prepare = |msg: u64, text: &'static str| {
        let shared = shared.clone();
        let io = io.clone();
        let path = root.path().display().to_string();
        async move {
            let mut session = Selection::settle(
                (&io, &shared, &Claude),
                (channel, None),
                ThreadStart::default(),
                (None, false, path),
                "resumed",
                None,
            )
            .await;
            session.session_id = Some("claude-live".into());
            let message = MessageId::new(msg);
            let cancel = Arc::new(CancelToken::new());
            let mut start = TurnStart {
                io: &io,
                cache: None,
                shared: &shared,
                token: "test-token",
                provider: &Claude,
                channel,
                author: (UserId::new(7), "member"),
                text,
                role: None,
                memory_scope: channel,
                parent: None,
                allowed_tools: vec![],
                channel_input: ChannelInput::new(&shared, channel, Vec::new(), false),
                session,
                cancel: cancel.clone(),
                owner: None,
                recorded: None,
                headless: false,
                discord_human: false,
                compact: false,
                opening: false,
            };
            let turn = ExecutionContext::new(Claude, id, 7, msg, text.into());
            let prompt = PromptContext {
                trigger: None,
                reply: None,
                thread_starter: false,
                profiles: PromptProfiles::for_intake(start.session.dispatch, message, true),
            };
            let prepared = match Box::pin(start.prepare(prompt, turn, None)).await {
                Ok(prepared) => prepared,
                Err(Unprepared::Rejected(reason)) => panic!("rejected: {reason}"),
                Err(Unprepared::Retry(reason)) => panic!("retry: {reason}"),
            };
            (prepared, cancel)
        }
    };

    let (slash_prepared, _) = run_prepare(m1 + 4, "/review").await;
    assert!(!slash_prepared.prompt.contains("codex-delta-quartz"));
    assert!(!slash_prepared.prompt.contains("[이전 대화 복원]"));
    visible(&pool, id, "claude", &[m1 + 4], None).await?;
    assert_eq!(
        channel_snapshot(&pool, id).await?["read"]["claude"]["seen"],
        m1
    );

    let (ordinary, cancel) = run_prepare(m1 + 5, "continue").await;
    assert!(
        ordinary.prompt.contains("codex-delta-quartz")
            && !ordinary.prompt.contains("claude-prior-amber"),
        "{}",
        ordinary.prompt
    );
    let (fallback, _) = cancel
        .fallback_instructions_with_pairs(
            Claude,
            Some(&ordinary.system),
            id,
            Some(("claude-live", None)),
        )
        .expect("late resume fallback armed on returning turn");
    assert!(
        fallback.contains("[직전 세션 session_id=claude-live]")
            && fallback.contains("prior-claude-a"),
        "{fallback}"
    );

    server.abort();
    pool.close().await;
    db.drop().await;
    Ok(())
}
