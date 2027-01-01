use super::*;
use crate::domain::ids::ChannelId;
use crate::services::chat::queue::input_owner::drive::claim_turn;
use serde_json::json;

#[tokio::test]
async fn a_discarded_claims_failed_reason_is_retried_once_by_the_existing_outbox_pg() {
    use poise::serenity_prelude::HttpBuilder;
    use std::sync::atomic::{AtomicBool, Ordering};
    let (_db, pool) = crate::services::chat::host_defer_gate::tests::postgres().await;
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
        Some(pool.clone()),
    );
    let channel = ChannelId::new(8212202);
    let mailbox = shared.mailbox(channel);
    mailbox
        .v2_adopt(
            crate::config::runtime_root()
                .unwrap()
                .join("runtime/reason-retry.json"),
            "reason-retry".into(),
        )
        .await
        .unwrap();
    for id in [1, 2] {
        let item:PendingQueueItem = serde_json::from_value(json!({"author_id":7,"message_id":id,"channel_id":channel.get(),"queued_generation":1,"merge_consecutive":true,"text":format!("original {id}")})).unwrap();
        mailbox
            .v2_admit_ticket(item, format!("reason-{id}"))
            .await
            .unwrap();
    }
    let front = mailbox
        .v2_request(|slot| {
            let owner = slot.as_mut().unwrap();
            let front = owner.front().unwrap();
            owner.grant_front(&front)?;
            Ok(front)
        })
        .await
        .unwrap();
    let claim = claim_turn(&mailbox, front.1.message_id, &front)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claim.followers().len(), 1);
    let recovery = MissingRecovery::default();
    recovery.mark();
    let failure = Failure::claimed(&mailbox, &claim).with_recovery(recovery);
    let failing = Arc::new(AtomicBool::new(true));
    let calls = Arc::new(std::sync::Mutex::new(
        Vec::<(bool, serde_json::Value)>::new(),
    ));
    let (post_fails, recorded) = (failing.clone(), calls.clone());
    let app=axum::Router::new().fallback(axum::routing::any(move |body:axum::body::Bytes| {
        let (post_fails,recorded)=(post_fails.clone(),recorded.clone());
        async move {
            let value:serde_json::Value=serde_json::from_slice(&body).unwrap_or_default();
            let failed=post_fails.load(Ordering::SeqCst);
            if value["embeds"][0]["description"].as_str().is_some_and(|s| s.contains("이전 대화를 이어 가지 못했어요. 글을 처리하지 못했어요")) {recorded.lock().unwrap().push((!failed,value));}
            if failed {return (axum::http::StatusCode::FORBIDDEN,axum::Json(json!({"code":50013,"message":"fixture transport unavailable"})));}
            (axum::http::StatusCode::OK,axum::Json(json!({"id":"900002","channel_id":"8212202","content":"reason","author":{"id":"42","username":"fixture","discriminator":"0001","avatar":null},"timestamp":"2026-11-17T00:00:00+00:00","edited_timestamp":null,"tts":false,"mention_everyone":false,"mentions":[],"mention_roles":[],"attachments":[],"embeds":[],"pinned":false,"type":0})))
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http = Arc::new(
        HttpBuilder::new("test-token")
            .proxy(format!("http://{}", listener.local_addr().unwrap()))
            .ratelimiter_disabled(true)
            .build(),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let _http = crate::services::chat::state::test_rest::install(http);
    let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
    shared.settings.write().await.allowed_channel_ids = vec![channel.get()];
    registry.register("claude".into(), shared.clone()).await;
    assert_eq!(
        failure
            .clone()
            .commit(
                Kind::Opaque,
                "new execution unavailable".into(),
                Some(shared.clone()),
                channel,
                None
            )
            .await
            .unwrap(),
        Some(true)
    );
    let state = mailbox
        .v2_request(|slot| slot.as_ref().unwrap().json())
        .await
        .unwrap();
    assert_eq!(state["items"], json!([]));
    assert_eq!(state["retained_inputs"], json!([]));
    assert_eq!(
        calls.lock().unwrap().iter().filter(|(ok, _)| *ok).count(),
        0
    );
    let rows = sqlx::query_as::<_, (i64, String, String)>(
        "SELECT id,status,content FROM message_outbox WHERE reason_code='hosted.recovery_refusal'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        rows.len(),
        1,
        "a failed final send must hand the reason to the existing outbox"
    );
    assert_eq!(rows[0].1, "pending");
    assert!(!rows[0].2.contains("original 1"));
    let later:PendingQueueItem=serde_json::from_value(json!({"author_id":7,"message_id":3,"channel_id":channel.get(),"queued_generation":1,"text":"later"})).unwrap();
    mailbox
        .v2_admit_ticket(later.clone(), "later".into())
        .await
        .unwrap();
    assert_eq!(
        failure
            .clone()
            .commit(
                Kind::Opaque,
                "repeated failure".into(),
                Some(shared.clone()),
                channel,
                None
            )
            .await
            .unwrap(),
        None
    );
    failing.store(false, Ordering::SeqCst);
    let pool = Arc::new(pool);
    assert_eq!(
        crate::server::outbox_worker::drain_message_outbox_once(&pool, &registry, "reason-retry")
            .await,
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT status FROM message_outbox WHERE id=$1")
            .bind(rows[0].0)
            .fetch_one(pool.as_ref())
            .await
            .unwrap(),
        "sent"
    );
    assert_eq!(
        crate::server::outbox_worker::drain_message_outbox_once(&pool, &registry, "reason-repeat")
            .await,
        0
    );
    assert_eq!(
        failure
            .commit(
                Kind::Opaque,
                "repeated again".into(),
                Some(shared),
                channel,
                None
            )
            .await
            .unwrap(),
        None
    );
    let state = mailbox
        .v2_request(|slot| slot.as_ref().unwrap().json())
        .await
        .unwrap();
    assert_eq!(state["items"], json!([later]));
    assert_eq!(state["retained_inputs"], json!([]));
    let calls = calls.lock().unwrap();
    assert_eq!(calls.iter().filter(|(ok, _)| *ok).count(), 1);
    assert!(calls.len() >= 2);
    let nonce = &calls[0].1["nonce"];
    assert!(nonce.is_string());
    for (_, body) in calls.iter() {
        assert_eq!(&body["nonce"], nonce);
        assert_eq!(body["enforce_nonce"], true);
        assert_eq!(body["message_reference"]["message_id"], "1");
        assert_eq!(body["message_reference"]["fail_if_not_exists"], false);
    }
    server.abort();
}

#[tokio::test(flavor = "current_thread")]
async fn agy_missing_endpoint_keeps_the_original_and_queues_one_notice_pg() {
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
    use crate::services::chat::queue::retained_notice;
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let (_db, pool) = crate::services::chat::host_defer_gate::tests::postgres().await;
    let mut shared =
        crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
            pool.clone(),
        ));
    let provider = ProviderKind::Antigravity;
    Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
    let channel = ChannelId::new(8212203);
    let mut prior = test_support::owner(&channel.to_string());
    prior.provider = provider.as_str().into();
    prior.logical_key = format!("fixture-{channel}");
    prior.discord_token_hash = shared.token_hash.clone();
    prior.runtime_root = root.path().display().to_string();
    let _hosts = crate::config::session_hosts::force_for_test(Some(&prior.owner_node), &[]);
    let mut bound = test_support::record(
        &prior,
        &uuid::Uuid::new_v4().simple().to_string(),
        HostedState::Bound,
    );
    bound.location.as_mut().unwrap().host = "herdr".into();
    bound.expected.as_mut().unwrap().binding_provider = prior.provider.clone();
    test_support::insert_session(&pool, &bound).await;
    let mailbox = shared.mailbox(channel);
    mailbox
        .v2_ensure_channel(&shared.queue_persistence_context(&provider), channel)
        .await
        .unwrap();
    let item: PendingQueueItem = serde_json::from_value(json!({
        "author_id": 7, "message_id": 42, "channel_id": channel.get(),
        "queued_generation": 1, "text": "previous conversation"
    }))
    .unwrap();
    mailbox
        .v2_admit_ticket(item, "agy-missing".into())
        .await
        .unwrap();
    let (owner, _) = OwnerTurn::claimed_for_test(&shared, channel).await;
    let key = format!(
        "{}/{}/{}:fixture-{channel}",
        prior.provider, prior.discord_token_hash, prior.owner_node
    );
    let refusal = crate::services::turn_host::intake_refusal_before_turn(
        Some(&pool),
        &provider,
        channel.get(),
        || async { Some(key) },
    )
    .await
    .unwrap();
    let kind = confirmed_front(&refusal, &shared, channel, InputOrigin::Discord)
        .await
        .unwrap();
    Failure::owner(&owner)
        .commit(kind, refusal.reason_code().into(), None, channel, None)
        .await
        .unwrap();
    let kept = mailbox
        .v2_request(|slot| Ok(slot.as_ref().unwrap().json()?["retained_inputs"].clone()))
        .await
        .unwrap();
    assert_eq!(
        kept[0]["input"]["original"]["text"],
        "previous conversation"
    );
    for _ in 0..2 {
        retained_notice::enqueue(
            &pool,
            provider.as_str(),
            channel.get(),
            "agy-missing",
            &kept[0],
            None,
        )
        .await
        .unwrap();
    }
    let posted: Vec<String> =
        sqlx::query_scalar("SELECT content FROM message_outbox WHERE target = $1")
            .bind(format!("channel:{channel}"))
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(posted.len(), 1);
    assert!(posted[0].contains("보관") && posted[0].contains("다시 보내 주세요"));
}

#[tokio::test]
async fn live_host_change_preserves_input_and_explains_recovery_once_after_restart_pg() {
    use crate::config::session_hosts::force_at_for_test;
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedCasOutcome::Written, HostedLookup, HostedLookupKey, bind_pg,
        load_hosted_execution_pg, record_launch_evidence_pg, test_support,
    };
    use crate::services::chat::queue::input_owner::{notice, recovery};
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    use crate::services::turn_host::{ExecutionMode, intake_refusal_before_turn_in_mode};
    use crate::services::turn_orchestrator::{ChannelMailboxRegistry, test_support::queue_item};

    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let (db, pool) = crate::services::chat::host_defer_gate::tests::postgres().await;
    for (id, provider, thread) in [
        (8212210, ProviderKind::Claude, false),
        (8212211, ProviderKind::Codex, false),
        (8212212, ProviderKind::Antigravity, false),
        (8212213, ProviderKind::Claude, true),
    ] {
        let mut shared =
            crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
                pool.clone(),
            ));
        Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
        let channel = ChannelId::new(id);
        let parent = if thread { id + 1 } else { id };
        let _relation = force_relation_for_test(
            id,
            if thread {
                Relation::Child { parent }
            } else {
                Relation::NotChild
            },
        );
        let mut prior = test_support::owner(&channel.to_string());
        prior.provider = provider.as_str().into();
        prior.logical_key = format!("fixture-{channel}");
        prior.discord_token_hash = shared.token_hash.clone();
        prior.runtime_root = root.path().display().to_string();
        let key = format!(
            "{}/{}/{}:{}",
            prior.provider, prior.discord_token_hash, prior.owner_node, prior.logical_key
        );
        let observe = async || {
            let HostedLookup::Found(row) =
                load_hosted_execution_pg(&pool, HostedLookupKey::SessionKey(&key)).await
            else {
                panic!("existing session was lost");
            };
            row
        };
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let mut pending = test_support::pending(&prior, &nonce);
        let mut at = test_support::location("pane");
        at.named_session = crate::domain::provider::naming::build_hosted_session_name(id);
        at.socket_addr = root.path().join("old.sock").display().to_string();
        pending
            .launch
            .as_mut()
            .unwrap()
            .socket_addr
            .clone_from(&at.socket_addr);
        let hosts = |socket, node: &str| {
            force_at_for_test(
                Some(&prior.owner_node),
                &[(parent, node)],
                root.path().join(socket),
                Some("hosted.default"),
            )
        };
        let _old = hosts("old.sock", &prior.owner_node);
        let judge = async || {
            intake_refusal_before_turn_in_mode(
                Some(&pool),
                &provider,
                id,
                || async { Some(key.clone()) },
                ExecutionMode::Interactive,
            )
            .await
        };
        test_support::insert_session(&pool, &pending).await;
        for (socket, node) in [
            ("new.sock", prior.owner_node.as_str()),
            ("old.sock", "other"),
        ] {
            let _moved = hosts(socket, node);
            assert!(matches!(
                judge().await,
                Some(HostedRefusal::HostedUnconfigured { .. })
            ));
        }
        let mut expected = test_support::expected(&nonce, 100);
        expected.binding_provider.clone_from(&prior.provider);
        assert_eq!(
            record_launch_evidence_pg(&pool, &observe().await, &prior, &nonce, at, expected).await,
            Ok(Written)
        );
        assert_eq!(
            bind_pg(&pool, &observe().await, &prior, &nonce).await,
            Ok(Written)
        );
        let bound = observe().await;
        assert!(!matches!(
            judge().await,
            Some(HostedRefusal::HostedUnconfigured { .. })
        ));
        let mailbox = shared.mailbox(channel);
        let path = root.path().join(format!("runtime/queue-{id}.json"));
        mailbox
            .v2_adopt(path.clone(), "placement".into())
            .await
            .unwrap();
        mailbox
            .v2_admit_ticket(
                queue_item(id, 42, 7, 1, "previous conversation"),
                "prior".into(),
            )
            .await
            .unwrap();
        let _changed = hosts("new.sock", &prior.owner_node);
        let (owner, _) = OwnerTurn::claimed_for_test(&shared, channel).await;
        let refusal = judge().await.unwrap();
        let kind = confirmed_front(&refusal, &shared, channel, InputOrigin::Discord)
            .await
            .unwrap();
        assert_eq!(
            Failure::owner(&owner)
                .commit(kind, refusal.reason_code().into(), None, channel, None)
                .await,
            Ok(Some(true))
        );
        drop((owner, mailbox, shared));

        let registry = ChannelMailboxRegistry::default();
        let recovered = registry.handle(channel);
        recovery::prepare_owner(
            &recovered,
            (path, "placement".into()),
            Some(&pool),
            id,
            40_000,
        )
        .await
        .unwrap();
        for count in [1, 0] {
            assert_eq!(
                notice::drain_synchronously_for_tests(&pool, &recovered, provider.as_str(), id)
                    .await,
                Ok(count)
            );
        }
        let state = recovered
            .v2_request(|slot| slot.as_ref().unwrap().json())
            .await
            .unwrap();
        assert_eq!(state["retained_inputs"].as_array().unwrap().len(), 1);
        assert_eq!(
            state["retained_inputs"][0]["input"]["original"]["text"],
            "previous conversation"
        );
        assert!(state["items"].as_array().is_none_or(Vec::is_empty));
        assert_eq!(observe().await, bound);
        let posted: Vec<String> =
            sqlx::query_scalar("SELECT content FROM message_outbox WHERE target = $1")
                .bind(format!("channel:{channel}"))
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(posted.len(), 1);
        for instruction in [
            "컴퓨터",
            "보관",
            "대화를 끝낸",
            "설정을 확인",
            "재시작",
            "다시 보내",
        ] {
            assert!(posted[0].contains(instruction), "{}", posted[0]);
        }
    }
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[test]
fn missing_attached_folder_keeps_each_input_and_releases_the_queue_pg() {
    use super::super::owner_input::start_granted_front;
    use crate::services::chat::admin_host_guard::tests::{api_child, intake_replay_rt};
    use crate::services::chat::input::start::HeadlessHost;
    use crate::services::chat::queue::input_owner::notice;
    use crate::services::chat::status::HostedReadyChannel;
    use crate::services::session_host::hosted_turn_launch::tests::bind_resume::attach_conversation;
    use crate::services::turn_orchestrator::test_support::queue_item;
    use crate::test_support::wait::{WAIT_CAP, await_within};
    if !api_child(concat!(
        module_path!(),
        "::missing_attached_folder_keeps_each_input_and_releases_the_queue_pg"
    )) {
        return;
    }
    intake_replay_rt().block_on(async {
        let id = 8212225;
        let channel = ChannelId::new(id);
        let provider = ProviderKind::Codex;
        let host = HeadlessHost::with_transport(&[channel], provider.clone(), false).await;
        let ready = HostedReadyChannel::codex(id);
        host.hold_owner_wakes();
        let folder = tempfile::tempdir().unwrap();
        let binding = (&host.pool, &provider, host.shared.token_hash.as_str());
        attach_conversation(binding, id, folder.path()).await;
        folder.close().unwrap();
        let mailbox = host.shared.mailbox(channel);
        mailbox.v2_ensure_channel(&host.shared.queue_persistence_context(&provider), channel).await.unwrap();
        let context = json!({"origin":"headless","source":"api","request_owner":7,"request_owner_name":"caller"});
        mailbox.v2_admit_ticket_with_context(queue_item(id, 42, 7, 1, "first"), "queued".into(), context).await.unwrap();
        mailbox.v2_admit_ticket(queue_item(id, 43, 7, 1, "next"), "next".into()).await.unwrap();
        for message in [42, 43] {
            let front = mailbox.v2_request(|slot| {
                let owner = slot.as_mut().unwrap();
                let front = owner.front().unwrap();
                assert!(owner.grant_front(&front)?);
                Ok(front)
            }).await.unwrap();
            assert_eq!(front.1.message_id, message);
            let started = start_granted_front(host.shared.clone(), channel, front);
            assert!(await_within(started, WAIT_CAP).await.is_err());
            notice::drain_synchronously_for_tests(&host.pool, &mailbox, provider.as_str(), id).await.unwrap();
        }
        let state = mailbox.v2_request(|slot| {
            let owner = slot.as_ref().unwrap();
            assert!(!owner.front_outstanding());
            owner.json()
        }).await.unwrap();
        let kept = state["retained_inputs"].as_array().unwrap();
        assert_eq!(kept.len(), 2);
        for (row, text) in kept.iter().zip(["first", "next"]) {
            assert_eq!(row["input"]["original"]["text"], text);
            assert!(row["reason"].to_string().contains("thread_workspace_missing"));
        }
        let posts: Vec<String> = sqlx::query_scalar("SELECT content FROM message_outbox WHERE target = $1")
            .bind(format!("channel:{channel}")).fetch_all(&host.pool).await.unwrap();
        assert_eq!(posts.iter().filter(|p| p.contains("원문을 보관했어요")).count(), 2);
        drop((ready,mailbox));
        host.close().await;
    });
}

#[cfg(unix)]
#[test]
fn unsubmitted_headless_input_resumes_before_the_next_message_pg() {
    use super::super::owner_input::start_granted_front;
    use crate::services::chat::admin_host_guard::tests::{api_child, intake_replay_rt};
    use crate::services::chat::input::start::HeadlessHost;
    use crate::services::chat::queue::input_owner::drive::grant_stalled_for_tests;
    use crate::services::chat::status::HostedReadyChannel;
    use crate::services::turn_orchestrator::test_support::queue_item;
    if !api_child(concat!(
        module_path!(),
        "::unsubmitted_headless_input_resumes_before_the_next_message_pg"
    )) {
        return;
    }
    intake_replay_rt().block_on(async {
        let id = 8212237;
        let channel = ChannelId::new(id);
        let provider = ProviderKind::Codex;
        let host = HeadlessHost::with_provider(&[channel], provider.clone()).await;
        let ready = HostedReadyChannel::codex(id);
        host.hold_owner_wakes();
        let mailbox = host.shared.mailbox(channel);
        mailbox
            .v2_ensure_channel(&host.shared.queue_persistence_context(&provider), channel)
            .await
            .unwrap();
        let retired = json!({"origin":"headless","source":"api","request_owner":7,"is_dm":true});
        mailbox
            .v2_admit_ticket_with_context(
                queue_item(id, 41, 7, 1, "retired"),
                "retired".into(),
                retired,
            )
            .await
            .unwrap();
        let context = json!({"origin":"headless","source":"api","request_owner":7,
            "metadata":{"parent_channel_id":"8212236"}});
        mailbox
            .v2_admit_ticket_with_context(
                queue_item(id, 42, 7, 1, "first"),
                "queued".into(),
                context,
            )
            .await
            .unwrap();
        mailbox
            .v2_admit_ticket(queue_item(id, 43, 7, 1, "next"), "next".into())
            .await
            .unwrap();
        let retired = grant_stalled_for_tests(mailbox.clone(), id).await.unwrap();
        assert_eq!(retired.1.message_id, 41);
        assert!(
            start_granted_front(host.shared.clone(), channel, retired)
                .await
                .is_err()
        );
        let front = grant_stalled_for_tests(mailbox.clone(), id).await.unwrap();
        assert_eq!(front.1.message_id, 42);
        let state = mailbox
            .v2_request(|slot| slot.as_ref().unwrap().json())
            .await
            .unwrap();
        let kept = &state["retained_inputs"][0];
        assert_eq!(kept["input"]["original"]["text"], "retired");
        assert!(kept["reason"].to_string().contains("invalid_target"));
        let started = start_granted_front(host.shared.clone(), channel, front);
        assert!(started.await.is_err());
        let retry = grant_stalled_for_tests(mailbox.clone(), id).await.unwrap();
        assert_eq!((retry.1.message_id, retry.1.text.as_str()), (42, "first"));
        drop((ready, mailbox));
        host.close().await;
    });
}

#[cfg(unix)]
#[test]
fn queued_start_after_a_host_change_is_kept_with_instructions_pg() {
    use super::super::owner_input::start_granted_front;
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support as rows};
    use crate::services::chat::admin_host_guard::tests::{api_child, intake_replay_rt};
    use crate::services::chat::catch_up::classification_order_tests::agy_boot;
    use crate::services::chat::input::start::HeadlessHost;
    use crate::services::chat::queue::input_owner::notice;
    use crate::services::turn_orchestrator::test_support::queue_item;
    use crate::test_support::wait::{WAIT_CAP, await_within};

    if !api_child(concat!(
        module_path!(),
        "::queued_start_after_a_host_change_is_kept_with_instructions_pg"
    )) {
        return;
    }
    intake_replay_rt().block_on(async {
        let mut seen = Vec::new();
        for (id, provider) in [
            (8212220, ProviderKind::Claude),
            (8212221, ProviderKind::Codex),
            (8212222, ProviderKind::Antigravity),
        ] {
            let channel = ChannelId::new(id);
            let host = HeadlessHost::with_provider(&[channel], provider.clone()).await;
            let boot = (provider == ProviderKind::Antigravity).then(|| {
                crate::services::tui_o::ownership::gate(provider.as_str()).acquired();
                agy_boot(id, "book")
            });
            host.hold_owner_wakes();
            let mut owner = rows::owner(&channel.to_string());
            owner.provider = provider.as_str().into();
            owner.logical_key = format!("fixture-{channel}");
            owner.discord_token_hash = host.shared.token_hash.clone();
            owner.owner_node = "book".into();
            owner.runtime_root = crate::config::runtime_root().unwrap().display().to_string();
            let nonce = uuid::Uuid::new_v4().simple().to_string();
            let mut bound = rows::record(&owner, &nonce, HostedState::Bound);
            let at = bound.location.as_mut().unwrap();
            at.execution_node = "book".into();
            at.named_session = crate::domain::provider::naming::build_hosted_session_name(id);
            bound.expected.as_mut().unwrap().binding_provider = owner.provider.clone();
            rows::insert_session(&host.pool, &bound).await;

            let mailbox = host.shared.mailbox(channel);
            let queue = host.shared.queue_persistence_context(&provider);
            mailbox.v2_ensure_channel(&queue, channel).await.unwrap();
            let context = json!({
                "origin": "headless", "source": "api",
                "request_owner": 7, "request_owner_name": "caller"
            });
            mailbox
                .v2_admit_ticket_with_context(
                    queue_item(id, 42, 7, 1, "queued before the change"),
                    "queued".into(),
                    context,
                )
                .await
                .unwrap();
            let hosts = crate::config::session_hosts::force_at_for_test(
                Some("book"),
                &[(id, "book")],
                "/adk/moved.sock",
                Some("hosted.default"),
            );
            let front = mailbox
                .v2_request(|slot| {
                    let owner = slot.as_mut().unwrap();
                    let front = owner.front().unwrap();
                    owner.grant_front(&front)?;
                    Ok(front)
                })
                .await
                .unwrap();
            let started = start_granted_front(host.shared.clone(), channel, front);
            assert!(await_within(started, WAIT_CAP).await.is_err());
            notice::drain_synchronously_for_tests(&host.pool, &mailbox, provider.as_str(), id)
                .await
                .unwrap();
            let state = mailbox
                .v2_request(|slot| slot.as_ref().unwrap().json())
                .await
                .unwrap();
            let kept: Vec<_> = state["retained_inputs"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|kept| kept["input"]["original"]["text"].clone())
                .collect();
            let posted: Vec<String> =
                sqlx::query_scalar("SELECT content FROM message_outbox WHERE target = $1")
                    .bind(format!("channel:{channel}"))
                    .fetch_all(&host.pool)
                    .await
                    .unwrap();
            let told = posted
                .iter()
                .map(|text| text.contains("대화를 끝낸") && text.contains("다시 보내"))
                .collect::<Vec<_>>();
            seen.push((provider, kept, told));
            drop((hosts, boot, mailbox));
            host.close().await;
        }
        let kept = |provider| {
            (
                provider,
                vec![json!("queued before the change")],
                vec![true],
            )
        };
        assert_eq!(
            seen,
            [
                kept(ProviderKind::Claude),
                kept(ProviderKind::Codex),
                kept(ProviderKind::Antigravity)
            ]
        );
    });
}

#[cfg(unix)]
fn project_workspaces() -> crate::db::projects::Workspaces {
    let source: serde_json::Value = serde_yaml::from_str(include_str!(
        "../../../../../../tests/fixtures/pipeline/store.yaml"
    ))
    .unwrap();
    serde_json::from_value(source["workspaces"].clone()).unwrap()
}

#[cfg(unix)]
async fn project_stage(pool: &sqlx::PgPool, channel: u64) -> uuid::Uuid {
    use crate::db::projects::{self, items, runs};
    use crate::domain::pipeline::{ProjectInput, ProjectStatus};
    let ws = project_workspaces();
    let pipeline = json!({
        "pipeline":"observe","roles":{"writer":[{"agent":"lab-agent","provider":"claude"}]},
        "stages":[{"id":"observe","name":"확인","run":{"agent":"writer","brief":"확인한다"},"outputs":{"doc":"data"}}]
    });
    let project = ProjectInput {
        id: "demo".into(),
        name: "demo".into(),
        workspace_id: "lab".into(),
        status: ProjectStatus::Active,
        ..Default::default()
    };
    let pipeline = projects::pipelines::Expanded::plain(pipeline);
    projects::create(pool, &project, &pipeline, "test", &Default::default())
        .await
        .unwrap();
    let input = serde_json::from_value(json!({"id":"one","title":"one","body":"본문","priority":"1","acceptance":[{"id":"done","text":"된다"}]})).unwrap();
    let item = items::create(pool, "demo", input, "test").await.unwrap();
    let seat = runs::Seat {
        seat: true,
        load: &|_, _, _| Ok(0),
        ..runs::NO_SEAT
    };
    let run = runs::plan(pool, &ws, item.uid, seat, "test")
        .await
        .unwrap()
        .1
        .remove(0);
    runs::consume(pool, &ws, &Default::default(), run.id, "threads")
        .await
        .unwrap();
    runs::change(pool, &ws, item.uid, false, "test", |open| {
        open.case.runs[0].evidence["thread_id"] = json!(channel.to_string());
        Ok(())
    })
    .await
    .unwrap();
    run.id
}

#[cfg(unix)]
async fn project_card(pool: &sqlx::PgPool) -> serde_json::Value {
    let mut db = pool.acquire().await.unwrap();
    let cards = crate::db::projects::board::items(&mut db, "demo", Default::default(), None, 5)
        .await
        .unwrap();
    json!(cards[0].1)
}

#[cfg(unix)]
#[test]
fn project_first_input_survives_blocked_retry_cap_and_restart_pg() {
    first_screen(86_030_034, true, Answer::Accept);
}

#[test]
fn claude_first_screen_waits_for_start_once_after_restart_pg() {
    first_screen(86_126_071, false, Answer::Accept);
}

#[test]
fn claude_first_screen_refusal_and_close_release_the_input_pg() {
    first_screen(86_126_072, false, Answer::Decline);
    first_screen(86_126_073, false, Answer::Close);
    first_screen(86_126_074, false, Answer::CloseSetup);
    first_screen(86_126_075, false, Answer::CloseLogin);
}

#[derive(Clone, Copy)]
enum Answer {
    Accept,
    Decline,
    Close,
    CloseSetup,
    CloseLogin,
}

async fn reconnect_claude(shared: Arc<crate::services::chat::SharedData>) {
    use crate::services::chat::recovery::session_reader::reconnect_restarted_sessions_with_shared;
    tokio::task::spawn_blocking(move || {
        reconnect_restarted_sessions_with_shared(&shared, &ProviderKind::Claude)
    })
    .await
    .unwrap();
}

fn first_screen(id: u64, project: bool, answer: Answer) {
    use crate::services::chat::input::dispatch::boot_custody::test_support::clear_notice;
    use crate::services::chat::queue::cancel_backstop_test_support::set_owner_wake_for_tests;
    use crate::services::chat::watch::supervisor::tests::LiveSupervisor;
    use crate::services::chat::{
        button_cards::fixtures::with_desk,
        queue::input_owner::{
            admission,
            drive::{Drive, grant_stalled_for_tests, wake},
            effect::{Completion, PreparedPayload},
            notice, pump, recovery, routine,
        },
        watch::activity::choice_window::CHOICE_WINDOWS,
    };
    use crate::services::claude::hosted_turn::retry_probe;
    use crate::services::session_host::HostKind;
    use crate::services::turn_orchestrator::ChannelMailboxRegistry;
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use axum::http::Method;

    let reboot = !matches!(answer, Answer::Decline);
    with_desk(
        if matches!(answer, Answer::Accept) {
            HostKind::HerdrCore
        } else {
            HostKind::Rex
        },
        (id, Some(id + 10)),
        true,
        async |desk| {
            let pool = desk.rig.pool().clone();
            let shared = desk.rig.shared.clone();
            let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(id);
            let supervisor = LiveSupervisor::new(shared.clone(), shared.provider.clone(), id);
            let stage = if project {
                Some(project_stage(&pool, id).await)
            } else {
                None
            };
            let path = desk.rig.root.path().join("runtime/input.json");
            let registry = ChannelMailboxRegistry::default();
            let mailbox = if reboot {
                registry.handle(id.into())
            } else {
                shared.mailbox(id.into())
            };
            mailbox
                .v2_adopt(path.clone(), "owner".into())
                .await
                .unwrap();
            let (first, ticket) = if project {
                routine::synthetic_original("turn:42", id, "original", 7).unwrap()
            } else {
                use crate::services::turn_orchestrator::test_support::queue_item;
                (
                    queue_item(id, 8_000_000_000_000_000_000 + id, 7, 1, "original"),
                    admission::AdmissionTicket::new(),
                )
            };
            let message = first.message_id;
            assert!(matches!(
                admission::admit(&mailbox, &first, ticket).await,
                admission::Admission::Accepted(_)
            ));
            let front = grant_stalled_for_tests(mailbox.clone(), id).await.unwrap();
            let claim = claim_turn(&mailbox, message, &front)
                .await
                .unwrap()
                .unwrap();
            let (kind, text, hint) = match answer {
                Answer::CloseSetup => ("other", "Continue?", "초기 설정"),
                Answer::CloseLogin => ("auth", "sign in", "로그인"),
                _ => ("permission", "trust this folder", "이 폴더를 신뢰"),
            };
            desk.core.world().sessions[0].ask(kind, text);
            supervisor.tick().await;
            let card = desk.card(Method::POST, 1, hint).await.to_string();
            assert!(
                card.contains("터미널 목록") && !card.contains("버튼이 생겨요"),
                "{card}"
            );
            desk.answerable(1).await;
            let owner = CHOICE_WINDOWS.borrow().active[&id]
                .as_ref()
                .unwrap()
                .owner
                .clone();
            let nonce = desk.nonce.clone();
            let cause = if project {
                RetryWaitCause::PendingUnstarted { nonce }
            } else {
                RetryWaitCause::OwnLaunchTimeout { nonce }
            };
            let start = chrono::Utc::now().timestamp_millis() as u64;
            let failure = Failure::claimed(&mailbox, &claim);
            let read = retry_probe::read(
                pool.clone(),
                owner,
                id,
                Some("parent".into()),
                cause.clone(),
            );
            tokio::task::spawn_blocking(move || {
                failure.wait_for_retry(id, &ProviderKind::Claude, cause, read)
            })
            .await
            .unwrap();
            let mailbox = if reboot {
                let drained = registry
                    .restart_drain_all(&ProviderKind::Claude, &desk.rig.shared.token_hash)
                    .await;
                assert_eq!(drained.queued_count, 1);
                let mailbox = desk.rig.shared.mailbox(id.into());
                recovery::recover_owner(
                    &mailbox,
                    (path, "owner".into()),
                    None,
                    ("claude", id, start + 3_600_000),
                )
                .await
                .unwrap();
                assert!(grant_stalled_for_tests(mailbox.clone(), id).await.is_none());
                reconnect_claude(shared.clone()).await;
                desk.restart(|_| {}).await;
                desk.card(Method::PATCH, 1, hint).await;
                mailbox
            } else {
                mailbox
            };
            if let Some(stage) = stage {
                let card = project_card(&pool).await;
                assert_eq!(card["pending"]["reason"], "user_reply");
                let status =
                    crate::db::projects::board::status(&mut pool.acquire().await.unwrap(), "demo")
                        .await
                        .unwrap();
                assert_eq!(
                    status["items"][0]["decision_url"],
                    format!("https://discord.com/channels/12/{id}/1")
                );
                let waiting = card["pending"]["text"].as_str().unwrap();
                assert!(waiting.contains(hint) && waiting.contains("터미널 목록"));
                assert_eq!(
                    crate::db::projects::runs::get(&pool, stage)
                        .await
                        .unwrap()
                        .attempt,
                    1
                );
            } else {
                let path = desk.rig.root.path().join("runtime/notice.json");
                assert!(
                    clear_notice(&path, &shared, id.into(), message.into())
                        .await
                        .unwrap()
                );
            }
            assert_eq!(desk.posts(), 1);
            assert!(desk.keys().is_empty());
            let nonce = desk.nonce.clone();
            let target = mailbox.clone();
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let (pass, mut settled) = tokio::sync::mpsc::unbounded_channel();
            let drive = Arc::new(Drive {
                channel: id,
                mailbox: mailbox.clone(),
                shutdown: None,
                settled: Some(Arc::new(move || {
                    let _ = pass.send(());
                    Box::pin(async {})
                })),
                notice: None,
                handoff: Arc::new(move |front| {
                    let (tx, mailbox, nonce) = (tx.clone(), target.clone(), nonce.clone());
                    Box::pin(async move {
                        let claim = claim_turn(&mailbox, message, &front)
                            .await
                            .unwrap()
                            .unwrap();
                        let prepared = PreparedPayload {
                            frame: front.1.text,
                            sources: vec![],
                            attempt: json!({"nonce":nonce,"provider":"claude",
                                "target":{"host":"herdr_core","owner":"drive","root":"/drive","execution_nonce":nonce},
                                "source":{"kind":"pre_source","expected_session_id":null,"expected_transcript":null,"binding_watermark":null}}),
                        };
                        pump::submit_front(
                            &mailbox,
                            Some(claim),
                            prepared,
                            Arc::new(move || start),
                            Box::new(move |frame| {
                                tx.send(frame).unwrap();
                                Ok(Completion::Submitted)
                            }),
                        )
                        .await?
                        .for_handoff()
                    })
                }),
            });
            for _ in 0..2 {
                wake(drive.clone());
                await_within(settled.recv(), WAIT_CAP).await.unwrap();
                assert!(rx.try_recv().is_err());
            }
            let old =
                set_owner_wake_for_tests(id.into(), Some(Arc::new(move || wake(drive.clone()))));
            if !matches!(answer, Answer::Accept) {
                let code = matches!(answer, Answer::Decline).then_some(1);
                desk.core.world().sessions[0].end(code);
                desk.tick().await;
                await_within(settled.recv(), WAIT_CAP).await.unwrap();
                assert_eq!(
                    notice::drain(&pool, &mailbox, "claude", id, None)
                        .await
                        .unwrap(),
                    1
                );
            } else {
                desk.core.world().sessions[0].report("idle");
                desk.tick().await;
                assert!(grant_stalled_for_tests(mailbox.clone(), id).await.is_none());
                let path = desk.rig.root.path().join("parent.jsonl");
                desk.hook(
                    "SessionStart",
                    "",
                    None,
                    json!({"session_id":"parent","source":"startup","transcript_path":path}),
                )
                .await;
                desk.tick().await;
                await_within(settled.recv(), WAIT_CAP).await.unwrap();
                assert_eq!(rx.try_recv().unwrap(), "original");
                desk.card(Method::PATCH, 1, "창이 닫혔어요").await;
                if project {
                    assert!(project_card(&pool).await["pending"].is_null());
                }
            }
            desk.tick().await;
            set_owner_wake_for_tests(id.into(), old);
            assert!(
                mailbox
                    .v2_request(|s| Ok(s.as_ref().unwrap().front().is_none()))
                    .await
                    .unwrap()
            );
            assert!(rx.try_recv().is_err());
        },
    );
}

#[cfg(unix)]
#[test]
fn project_running_question_closes_when_host_ends_pg() {
    use crate::services::chat::button_cards::fixtures::with_desk;
    use crate::services::session_host::HostKind;
    use axum::http::Method;
    let id = 86_030_036;
    with_desk(HostKind::Rex, (id, Some(86_030_037)), false, async |desk| {
        let pool = desk.rig.pool();
        project_stage(pool, id).await;
        desk.core.world().sessions[0].report("working");
        desk.tick().await;
        desk.ask("other", "Continue working? /home/alice/project")
            .await;
        desk.card(Method::POST, 1, "Continue working?").await;
        desk.answerable(1).await;
        let card = project_card(pool).await;
        assert_eq!(card["pending"]["reason"], "user_reply");
        let waiting = card["pending"]["text"].as_str().unwrap();
        assert!(waiting.contains("Continue working?") && !waiting.contains("alice"));
        desk.core.world().sessions[0].end(Some(0));
        desk.tick().await;
        desk.card(Method::PATCH, 1, "창이 닫혔어요").await;
        assert!(project_card(pool).await["pending"].is_null());
        assert_eq!(desk.posts(), 1);
        assert!(desk.keys().is_empty());
    });
}

#[cfg(unix)]
#[test]
fn project_silent_start_shows_one_post_and_reason_by_two_minutes_pg() {
    silent_start(86_743_801, StartEvent::Deadline);
}

#[cfg(unix)]
#[test]
fn project_silent_start_normal_signal_needs_no_notice_pg() {
    silent_start(86_743_802, StartEvent::Normal);
}

#[cfg(unix)]
#[test]
fn project_silent_start_rechecks_keep_the_input_without_reposting_pg() {
    silent_start(86_743_803, StartEvent::Recheck);
}

#[cfg(unix)]
#[test]
fn project_silent_start_late_signal_resumes_and_closes_the_post_pg() {
    silent_start(86_743_804, StartEvent::Late);
}

#[cfg(unix)]
#[test]
fn project_silent_start_restart_keeps_the_same_post_pg() {
    silent_start(86_743_805, StartEvent::Restart);
}

#[cfg(unix)]
#[test]
fn project_silent_start_cancel_closes_the_post_pg() {
    silent_start(86_743_806, StartEvent::Cancel);
}

#[cfg(unix)]
#[test]
fn project_silent_start_exit_before_signal_keeps_the_input_for_relaunch_pg() {
    silent_start(86_743_807, StartEvent::Exit);
}

#[cfg(unix)]
#[test]
fn chat_silent_start_keeps_the_original_retry_pg() {
    silent_start(86_743_808, StartEvent::Chat);
}

#[cfg(unix)]
#[test]
fn project_unreadable_start_retries_without_a_false_failure_pg() {
    silent_start(86_743_809, StartEvent::Unreadable);
}

#[cfg(unix)]
#[derive(Clone, Copy)]
enum StartEvent {
    Unreadable,
    Exit,
    Chat,
    Deadline,
    Normal,
    Recheck,
    Late,
    Restart,
    Cancel,
}

#[cfg(unix)]
fn silent_start(id: u64, event: StartEvent) {
    use crate::services::chat::{
        button_cards::fixtures::with_silent_desk,
        queue::input_owner::{
            admission,
            drive::{grant_stalled_for_tests, test_clock},
            routine,
        },
        watch::supervisor::tests::LiveSupervisor,
    };
    use crate::services::claude::hosted_turn::retry_probe;
    use crate::services::session_host::HostKind;
    use axum::http::Method;
    use tokio::time::{self, Duration};

    async fn elapse(seconds: u64) {
        time::pause();
        time::advance(Duration::from_secs(seconds)).await;
        time::resume();
    }

    let kind = if matches!(
        event,
        StartEvent::Recheck | StartEvent::Late | StartEvent::Unreadable
    ) {
        HostKind::Rex
    } else {
        HostKind::HerdrCore
    };
    with_silent_desk(kind, id, async |desk| {
        let pool = desk.rig.pool().clone();
        let shared = desk.rig.shared.clone();
        let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(id);
        let supervisor = LiveSupervisor::new(shared.clone(), shared.provider.clone(), id);
        let _delays = crate::services::claude_tui::owner_input::force_pre_key_hold_for_test(id);
        reconnect_claude(shared.clone()).await;
        if !matches!(event, StartEvent::Chat) {
            project_stage(&pool, id).await;
        }
        let started = crate::services::tui_prompt_dedupe::binding_context::execution_context(
            "claude",
            &desk.nonce,
        )
        .unwrap()
        .created_at
        .timestamp_millis() as u64;
        test_clock::pin(id, started);
        let mailbox = shared.mailbox(id.into());
        let path = desk.rig.root.path().join("runtime/input.json");
        mailbox
            .v2_adopt(path.clone(), "owner".into())
            .await
            .unwrap();
        let (first, ticket) = if matches!(event, StartEvent::Chat) {
            (
                crate::services::turn_orchestrator::test_support::queue_item(
                    id,
                    id + 1,
                    7,
                    1,
                    "original",
                ),
                admission::AdmissionTicket::new(),
            )
        } else {
            routine::synthetic_original("turn:42", id, "original", 7).unwrap()
        };
        assert!(matches!(
            admission::admit(&mailbox, &first, ticket).await,
            admission::Admission::Accepted(_)
        ));
        let front = grant_stalled_for_tests(mailbox.clone(), id).await.unwrap();
        let claim = claim_turn(&mailbox, first.message_id, &front)
            .await
            .unwrap()
            .unwrap();
        let start = json!({"session_id":"parent","source":"startup","transcript_path":desk.rig.root.path().join("parent.jsonl")});
        if matches!(event, StartEvent::Normal) {
            desk.hook("SessionStart", "", None, start).await;
            supervisor.tick().await;
            elapse(121).await;
            desk.tick().await;
            let card = project_card(&pool).await;
            assert_eq!(card["phases"][0]["kind"], "running");
            assert!(card["pending"].is_null());
            assert_eq!(desk.posts(), 0);
            return;
        }
        let (cause, read) = if matches!(event, StartEvent::Recheck) {
            elapse(30).await;
            let cause = RetryWaitCause::PendingUnstarted {
                nonce: desk.nonce.clone(),
            };
            let read = retry_probe::read(
                pool.clone(),
                desk.owner.clone(),
                id,
                Some("parent".into()),
                cause.clone(),
            );
            (cause, read)
        } else {
            time::pause();
            let wait = retry_probe::StartWait::new((&pool, &desk.owner, id), "parent", &desk.nonce);
            assert!(wait.remaining(None, "/").is_ok());
            time::advance(Duration::from_secs(30)).await;
            wait.remaining(None, "/").unwrap_err();
            time::resume();
            retry_probe::take().unwrap()
        };
        test_clock::pin(id, started + 30_000);
        desk.core.world().status_unavailable = matches!(event, StartEvent::Unreadable);
        let failure = Failure::claimed(&mailbox, &claim);
        tokio::task::spawn_blocking(move || {
            failure.wait_for_retry(id, &ProviderKind::Claude, cause, read)
        })
        .await
        .unwrap();
        supervisor.tick().await;
        desk.tick().await;
        if matches!(event, StartEvent::Chat) {
            let notice = mailbox
                .v2_request(move |slot| {
                    let owner = slot.as_mut().unwrap();
                    let notice = owner.claim_hold_notice(started + 121_000)?;
                    owner.tick(started + 121_000)?;
                    Ok(notice)
                })
                .await
                .unwrap()
                .expect("the original input needs a delay notice");
            assert_eq!(notice.reply_to, Some(first.message_id));
            assert!(!notice.delivered);
            use crate::services::chat::queue::input_owner::delay_notice::{
                DelayNotice, waiting_text,
            };
            let body = waiting_text(&DelayNotice::Discord(shared.clone()), id, &notice).await;
            assert!(
                body.contains("Claude를 처음 켜면 동의 창이 뜰 수 있어요"),
                "{body}"
            );
            assert!(
                body.contains(&desk.owner.owner_node) && body.contains(&desk.owner.logical_key),
                "{body}"
            );
            assert!(body.contains("터미널") && body.contains("열고"), "{body}");
            assert!(
                !body.contains('@') && !body.contains("자동으로 전달"),
                "{body}"
            );
            let retry = grant_stalled_for_tests(mailbox.clone(), id).await.unwrap();
            assert_eq!(retry.1.message_id, first.message_id);
            assert_eq!(desk.posts(), 0);
            return;
        }
        desk.core.world().status_unavailable = false;
        test_clock::pin(id, started + 119_000);
        desk.tick().await;
        assert!(project_card(&pool).await["pending"].is_null());
        assert_eq!(desk.posts(), 0);
        elapse(91).await;
        test_clock::pin(id, started + 120_000);
        mailbox
            .v2_request(move |slot| slot.as_mut().unwrap().tick(started + 120_000))
            .await
            .unwrap();
        desk.tick().await;
        if matches!(event, StartEvent::Unreadable) {
            let card = project_card(&pool).await;
            assert!(card["pending"].is_null(), "{}", card["pending"]);
            assert_eq!(card["phases"][0]["kind"], "running");
            assert_eq!(desk.posts(), 0);
            let retry = grant_stalled_for_tests(mailbox.clone(), id)
                .await
                .expect("the original input must be available for retry");
            assert_eq!(retry.1.message_id, first.message_id);
            assert_eq!(retry.1.text, "original");
            return;
        }
        desk.answerable(1).await;
        let card = project_card(&pool).await;
        assert_eq!(
            (card["pending"]["reason"].as_str(), desk.posts()),
            (Some("user_reply"), 1),
            "{card}"
        );
        assert!(
            card["pending"]["text"]
                .as_str()
                .unwrap()
                .contains("시작하지 못함")
        );
        assert_eq!(card["phases"][0]["kind"], "user_reply");
        assert_eq!(card["pending"]["stage"], "observe");
        let body = desk
            .card(Method::POST, 1, "시작하지 못함")
            .await
            .to_string();
        assert!(
            ["로그인", "폴더 신뢰", "첫 안내"]
                .iter()
                .all(|s| body.contains(s)),
            "{body}"
        );
        match event {
            StartEvent::Exit => {
                desk.core.world().sessions[0].end(Some(1));
                desk.tick().await;
                let retry = grant_stalled_for_tests(mailbox.clone(), id).await.unwrap();
                assert_eq!(retry.1.message_id, first.message_id);
                assert_eq!(retry.0, front.0);
            }
            StartEvent::Late => {
                desk.hook("SessionStart", "", None, start).await;
                desk.tick().await;
            }
            StartEvent::Cancel => {
                crate::db::projects::control::act(
                    &pool,
                    &project_workspaces(),
                    ("demo", "one"),
                    &crate::domain::pipeline::Action::Cancel {
                        reason: "취소".into(),
                    },
                    "test",
                )
                .await
                .unwrap();
                elapse(61).await;
            }
            StartEvent::Restart => {
                use crate::services::chat::queue::input_owner::recovery;

                let (registry, token) = shared.queue_fixture_parts();
                let drained = registry
                    .restart_drain_all(&ProviderKind::Claude, token)
                    .await;
                assert_eq!(drained.queued_count, 1);
                registry.remove_fixture_for_test(id.into());
                let restored = shared.mailbox(id.into());
                recovery::recover_owner(
                    &restored,
                    (path, "owner".into()),
                    None,
                    (
                        "claude",
                        id,
                        chrono::Utc::now().timestamp_millis() as u64 + 3_600_000,
                    ),
                )
                .await
                .unwrap();
                assert!(grant_stalled_for_tests(restored, id).await.is_none());
                desk.restart(|_| {}).await;
                desk.card(Method::PATCH, 1, "시작하지 못함").await;
            }
            StartEvent::Recheck => {
                for _ in 0..3 {
                    elapse(60).await;
                    desk.tick().await;
                    assert!(grant_stalled_for_tests(mailbox.clone(), id).await.is_none());
                }
            }
            _ => {}
        }
        if matches!(
            event,
            StartEvent::Late | StartEvent::Cancel | StartEvent::Exit
        ) {
            let closed = desk.card(Method::PATCH, 1, "끝났어요").await;
            assert!(!closed.to_string().contains("시작하지 못함"));
            let card = project_card(&pool).await;
            assert!(card["pending"].is_null());
            if matches!(event, StartEvent::Late) {
                assert_eq!(card["phases"][0]["kind"], "running");
                let resumed = grant_stalled_for_tests(mailbox.clone(), id).await.unwrap();
                assert_eq!(resumed.1.message_id, first.message_id);
                assert_eq!(resumed.1.text, "original");
            } else if matches!(event, StartEvent::Cancel) {
                assert_eq!(card["status"], "cancelled");
            }
        } else {
            desk.answerable(1).await;
            assert_eq!(project_card(&pool).await["pending"]["reason"], "user_reply");
        }
        assert_eq!(desk.posts(), 1);
        assert!(desk.keys().is_empty());
    });
}
