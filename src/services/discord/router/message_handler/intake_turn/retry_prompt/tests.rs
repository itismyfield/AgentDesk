use super::*;
use crate::services::discord::internal_api::with_scoped_for_tests;
use crate::services::discord::make_shared_data_for_tests_with_storage;
use crate::services::discord::router::message_handler::turn_context::TurnContext;
use crate::services::discord::turn_finalizer::execution_context::ExecutionContext;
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
