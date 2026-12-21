use super::*;
use crate::services::discord::internal_api::with_scoped_for_tests;
use crate::services::discord::turn_bridge::recovery_text;
use crate::services::discord::{inflight, make_shared_data_for_tests_with_storage};
use crate::services::turn_orchestrator::retry_prompt_codec::Preludes;
use crate::services::turn_orchestrator::{load_channel_pending_queue_checked, save_channel_queue};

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
async fn borrowed_preludes_survive_six_requeues_disk_restart_and_first_inflight_save_pg() {
    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());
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
    with_scoped_for_tests(0, Some(pool.clone()), async {
        recovery_text::store_turn_end_wip_warning(Some(&pool), &provider, channel.get(), "dirty")
            .await
            .unwrap();
        recovery_text::store_session_retry_context_with_audit(
            Some(&pool),
            channel.get(),
            "user: recover",
            None,
        )
        .await
        .unwrap();
    })
    .await;

    let local = db.connect_and_migrate_with_max_connections(1).await;
    sqlx::query(
        "CREATE TEMP TABLE kv_meta AS
         SELECT key, 'local:' || value AS value, expires_at FROM public.kv_meta",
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
            prepared.context.selected,
            Preludes {
                recovery: Some("local:user: recover".into()),
                wip: Some("local:dirty".into()),
            },
            "use the existing PG connection (explicit={})",
            source.pg_pool.is_some()
        );
        assert!(prepared.recovery.unwrap().audit_record.is_none());
    }
    local.close().await;
    {
        let _expired =
            crate::utils::bridge_deadline::ScopedBridgeDeadline::install(std::time::Instant::now());
        let prepared = prepare(&shared, &provider, channel, RetryPromptContext::raw(None)).await;
        assert_eq!(prepared.context.selected, Preludes::default());
    }

    let mut context = RetryPromptContext::raw(Some(raw.into()));
    let expected = "[WIP 리마인더 — 이전 턴 종료 시 커밋되지 않은 변경사항 감지]\n\ndirty\n\n[이전 대화 복원 — 새 세션 시작으로 최근 대화를 컨텍스트에 포함합니다]\n\nuser: recover\n\n[이전 대화 복원 끝 — 여기까지는 참고용이며, 아래가 지금 처리할 사용자 요청입니다.]\n\nquoted\r\n[WIP 리마인더] is user text\n";
    for attempt in 0..7 {
        let prepared = prepare(&shared, &provider, channel, context).await;
        assert_eq!(
            prepared.rendered.as_deref(),
            Some(expected),
            "SEVEN_ATTEMPTS_PROMPT_BYTES attempt={attempt}"
        );
        assert_eq!(prepared.context.raw.as_deref(), Some(raw));
        assert!(prepared.recovery.as_ref().unwrap().audit_record.is_some());
        let prompt = TurnContext {
            provider: &provider,
            session_id: None,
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
        for (kind, value) in [
            ("turn_end_wip_warning", "dirty"),
            ("session_retry_context", "user: recover"),
        ] {
            assert_eq!(
                store::peek(
                    Some(&pool),
                    &retry_prompt_store::key(kind, &provider, channel.get()),
                    None,
                )
                .await
                .as_deref(),
                Some(value),
                "PRE_INFLIGHT_DURABLE_OWNER attempt={attempt}"
            );
        }
        let requeued = if attempt % 2 == 0 {
            // Early-busy and enqueue failure have not removed anything from the channel stash.
            prepared.context.requeue()
        } else {
            let mut state = InflightTurnState::new(
                provider.clone(),
                channel.get(),
                None,
                77,
                731_401,
                731_402,
                body.into(),
                None,
                None,
                None,
                None,
                0,
            );
            state.followup_reply_context = prepared.snapshot(&prompt);
            inflight::save_inflight_state(&state).unwrap();
            let restored = inflight::load_inflight_state(&provider, channel.get()).unwrap();
            let snapshot = RetryPromptContext::restore(restored.followup_reply_context.clone());
            assert_eq!(
                snapshot.raw.as_deref(),
                Some(raw),
                "INFLIGHT_STORES_RAW_NOT_RENDERED"
            );
            assert_eq!(snapshot.selected.wip.as_deref(), Some("dirty"));
            restored.followup_reply_context
        };
        let item = queued(requeued, body);
        save_channel_queue(&provider, "prelude-tests", channel, &[item], None).unwrap();
        let (restored, _) =
            load_channel_pending_queue_checked(&provider, "prelude-tests", channel).unwrap();
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].text, body);
        context = ingress(restored[0].reply_context.clone(), true, false);
    }
    let context = prepare(&shared, &provider, channel, context).await.context;
    assert_ne!(context.selected, Preludes::default());
    retry_prompt_store::consume_confirmed(
        Some(&pool),
        &provider,
        channel.get(),
        "confirmed-turn",
        &context,
    )
    .await
    .unwrap();
    assert_eq!(
        store::peek(
            Some(&pool),
            &retry_prompt_store::key("turn_end_wip_warning", &provider, channel.get()),
            None,
        )
        .await,
        None
    );
    pool.close().await;
    db.drop().await;
}
