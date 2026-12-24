use crate::config::TestRuntimeRootGuard;
use crate::services::cluster::intake_turn::IntakeRequest;
use crate::services::discord::SharedData;
use crate::services::discord::queue_io::input_owner::admission::{Admission, AdmissionTicket};
use crate::services::discord::queue_io::input_owner::ingress::*;
use crate::services::discord::runtime_store::durable_probe::{Plan, Step, Watch};
use crate::services::discord::{TurnKind, make_shared_data_for_tests};
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::{ChannelMailboxHandle, PendingQueueItem};
use poise::serenity_prelude::ChannelId;
use poise::serenity_prelude::{MessageId, UserId};
use serde_json::json;

/// A booted process has a settled queue generation; a fresh test root has none.
fn seed_generation() {
    let path = crate::services::discord::runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "7").unwrap();
}

fn request(channel: u64, message: u64) -> IntakeRequest {
    IntakeRequest {
        intake_outbox_id: None,
        channel_id: ChannelId::new(channel),
        user_msg_id: MessageId::new(message),
        source_message_ids: vec![],
        busy_followup_retry_user_msg_id: MessageId::new(message),
        request_owner: UserId::new(7),
        request_owner_name: "author".into(),
        user_text: "raw\r\n_ WIP literal".into(),
        reply_to_user_message: false,
        defer_watcher_resume: false,
        wait_for_completion: false,
        merge_consecutive: false,
        reply_context: Some("raw quote".into()),
        has_reply_boundary: true,
        dm_hint: None,
        turn_kind: TurnKind::Foreground,
        prompt_origin: crate::services::cluster::intake_turn::IntakePromptOrigin::Unknown,
        preserve_on_cancel: true,
    }
}

async fn adopt(shared: &SharedData, channel: u64) -> (ChannelMailboxHandle, std::path::PathBuf) {
    let path = crate::services::discord::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join(shared.provider.as_str())
        .join(&shared.token_hash)
        .join(format!("{channel}.json"));
    let handle = shared.mailbox(ChannelId::new(channel));
    handle
        .v2_adopt(path.clone(), shared.token_hash.clone())
        .await
        .unwrap();
    (handle, path)
}

async fn snapshot(handle: &ChannelMailboxHandle) -> serde_json::Value {
    handle
        .v2_request(|slot| slot.as_ref().ok_or_else(|| "no owner".to_string())?.json())
        .await
        .unwrap()
}

#[tokio::test]
async fn real_enqueue_keeps_pending_raw_and_reuses_the_source_after_restart() {
    let _root = TestRuntimeRootGuard::new();
    seed_generation();
    let shared = make_shared_data_for_tests();
    let channel = 727_451;
    let (handle, path) = adopt(&shared, channel).await;
    let req = request(channel, 727_451_001);
    let mut raw = crate::services::discord::router::input_payload::owned_original(
        &req,
        false,
        vec!["local asset ref".into()],
        false,
    );
    raw.source_message_queued_generations[0].origin_id = Some("guid-recovered".into());
    let watch = Watch::new(
        &path,
        Plan {
            fail: vec![Step::ParentSync],
            ..Default::default()
        },
    );
    let enter = || {
        crate::services::discord::queue_io::mailbox_enqueue_observed_intervention(
            &shared,
            &ProviderKind::Claude,
            req.channel_id,
            raw.clone(),
            None,
        )
    };
    let pending = enter().await;
    assert!(
        !pending.enqueued && pending.persistence_error.is_some(),
        "durable before ACK"
    );
    drop(watch);
    handle
        .v2_adopt(path.clone(), shared.token_hash.clone())
        .await
        .unwrap();
    let mut replay = raw.clone();
    replay.queued_generation += 1;
    for source in &mut replay.source_message_queued_generations {
        source.queued_generation += 1;
    }
    let recovered = crate::services::discord::queue_io::mailbox_enqueue_observed_intervention(
        &shared,
        &ProviderKind::Claude,
        req.channel_id,
        replay,
        None,
    )
    .await;
    assert!(recovered.enqueued && recovered.persistence_error.is_none());
    let state = snapshot(&handle).await;
    assert_eq!(state["items"].as_array().unwrap().len(), 1);
    assert_eq!(state["items"][0]["text"], req.user_text);
    assert_eq!(
        state["items"][0]["source_message_queued_generations"][0]["origin_id"],
        "guid-recovered"
    );
    assert_eq!(
        state["items"][0]["pending_uploads"],
        json!(["local asset ref"])
    );
    assert_eq!(
        state["items"][0]["source_message_queued_generations"][0]["preserve_on_cancel"],
        true
    );
    assert_eq!(state["admission_sequence"], 1);
    assert_eq!(state["admission_receipts"].as_array().unwrap().len(), 1);
    assert!(enter().await.enqueued);
    let mut after = snapshot(&handle).await["items"].clone();
    let mut before = state["items"].clone();
    // Notice claims may advance while every custody field stays unchanged.
    for items in [&mut after, &mut before] {
        items[0]
            .as_object_mut()
            .unwrap()
            .remove("queue_notice_claimed");
    }
    assert_eq!(after, before);

    use crate::services::cluster::intake_turn::IntakePromptOrigin;
    let original_message = 940_000_007_290_501;
    let mut req = self::request(channel, original_message);
    assert!(
        !crate::services::discord::router::input_payload::owned_original(
            &req,
            false,
            Vec::new(),
            false,
        )
        .verified_human_origin()
    );
    req.prompt_origin = IntakePromptOrigin::DiscordHuman;
    let proved = crate::services::discord::router::input_payload::owned_original(
        &req,
        false,
        Vec::new(),
        false,
    );
    assert!(proved.verified_human_origin());
    let restored = original(&ProviderKind::Claude, req.channel_id, None, &proved).unwrap();
    let restored = crate::services::turn_orchestrator::pending_queue_item_to_intervention(
        restored.item,
        std::time::SystemTime::now(),
        std::time::Instant::now(),
    );
    assert!(restored.verified_human_origin());
    let mut second = req.clone();
    second.user_msg_id = MessageId::new(original_message + 1);
    let second = crate::services::discord::router::input_payload::owned_original(
        &second,
        false,
        Vec::new(),
        false,
    );
    let mut merged = proved.clone();
    merged.message_id = second.message_id;
    merged.source_message_ids.extend(second.source_message_ids);
    merged
        .source_message_queued_generations
        .extend(second.source_message_queued_generations);
    assert!(merged.verified_human_origin());
    merged.source_message_queued_generations[0].verified_human = false;
    assert!(!merged.verified_human_origin());
    assert!(
        !crate::services::discord::router::input_payload::owned_original(
            &req,
            true,
            Vec::new(),
            false,
        )
        .verified_human_origin()
    );
    req.source_message_ids
        .push(MessageId::new(original_message + 1));
    assert!(
        !crate::services::discord::router::input_payload::owned_original(
            &req,
            false,
            Vec::new(),
            false,
        )
        .verified_human_origin()
    );
}

#[tokio::test]
async fn two_identical_synthetic_originals_keep_their_own_tickets_through_pending() {
    let _root = TestRuntimeRootGuard::new();
    seed_generation();
    let shared = make_shared_data_for_tests();
    let (handle, path) = adopt(&shared, 727_452).await;
    let item: PendingQueueItem = serde_json::from_value(json!({
        "author_id":1,"message_id":8_000_000_000_000_001_452u64,"channel_id":727452,
        "queued_generation":5,"text":"identical synthetic raw"
    }))
    .unwrap();
    let first = Original::with_ticket(item.clone(), AdmissionTicket::new());
    let second = Original::with_ticket(item, AdmissionTicket::new());
    let watch = Watch::new(
        &path,
        Plan {
            fail: vec![Step::ParentSync],
            ..Default::default()
        },
    );
    assert!(matches!(first.admit(&handle).await, Admission::Pending(_)));
    drop(watch);
    handle
        .v2_adopt(path, shared.token_hash.clone())
        .await
        .unwrap();
    assert!(matches!(
        second.admit(&handle).await,
        Admission::Accepted(_)
    ));
    assert!(matches!(first.admit(&handle).await, Admission::Accepted(_)));
    let state = snapshot(&handle).await;
    assert_eq!(state["items"].as_array().unwrap().len(), 2);
    assert_eq!(state["admission_sequence"], 2);
    assert_ne!(first.ticket, second.ticket);
    assert_eq!(state["items"][0]["text"], state["items"][1]["text"]);
}

#[tokio::test]
async fn cancelled_source_is_not_reenqueued_by_its_committed_ticket() {
    let _root = TestRuntimeRootGuard::new();
    seed_generation();
    let shared = make_shared_data_for_tests();
    let (handle, path) = adopt(&shared, 727_453).await;
    let req = request(727_453, 940_000_727_453_001);
    let raw =
        crate::services::discord::router::input_payload::owned_original(&req, false, vec![], false);
    let admitted = original(&ProviderKind::Claude, req.channel_id, None, &raw).unwrap();
    assert!(matches!(
        admitted.admit(&handle).await,
        Admission::Accepted(_)
    ));
    let removed = crate::services::discord::queue_io::mailbox_cancel_queued_primary_message(
        &shared,
        &ProviderKind::Claude,
        req.channel_id,
        req.user_msg_id,
    )
    .await;
    assert!(removed.removed.is_some());
    handle
        .v2_adopt(path, shared.token_hash.clone())
        .await
        .unwrap();
    assert!(matches!(
        admitted.admit(&handle).await,
        Admission::Accepted(_)
    ));
    let mut reobserved = admitted.clone();
    reobserved.item.source_message_queued_generations[0].verified_human = true;
    assert!(matches!(
        reobserved.admit(&handle).await,
        Admission::Accepted(_)
    ));
    let mut foreign = serde_json::to_value(&reobserved.item).unwrap();
    foreign["source_message_queued_generations"][0]["origin"] = json!("http_start");
    reobserved.item = serde_json::from_value(foreign).unwrap();
    assert!(matches!(
        reobserved.admit(&handle).await,
        Admission::Rejected(_)
    ));
    assert!(
        snapshot(&handle).await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn original_bot_and_human_rights_survive_the_real_queue_entry() {
    let _root = TestRuntimeRootGuard::new();
    seed_generation();
    let shared = make_shared_data_for_tests();
    let (handle, _) = adopt(&shared, 727_454).await;
    for (offset, bot) in [(0, false), (1, true)] {
        let mut req = request(727_454, 727_454_001 + offset);
        req.preserve_on_cancel = !bot;
        let raw = crate::services::discord::router::input_payload::owned_original(
            &req,
            bot,
            vec![],
            false,
        );
        assert!(
            crate::services::discord::queue_io::mailbox_enqueue_observed_intervention(
                &shared,
                &ProviderKind::Claude,
                req.channel_id,
                raw,
                None,
            )
            .await
            .enqueued
        );
    }
    let state = snapshot(&handle).await;
    for (at, bot) in [(0, false), (1, true)] {
        assert_eq!(state["items"][at]["author_is_bot"], bot);
        assert_eq!(
            state["items"][at]["source_message_queued_generations"][0]["preserve_on_cancel"]
                .as_bool()
                .unwrap_or(false),
            !bot
        );
    }
}

#[tokio::test]
async fn antigravity_intake_does_not_use_an_installed_owner() {
    let _root = TestRuntimeRootGuard::new();
    seed_generation();
    let mut shared = make_shared_data_for_tests();
    std::sync::Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Antigravity;
    let mut req = request(727_461, 727_461_001);
    let (handle, _) = adopt(&shared, req.channel_id.get()).await;
    let before = snapshot(&handle).await;
    let provider = &shared.provider;
    assert_eq!(
        crate::services::discord::queue_io::input_owner::ingress::adopt(
            &shared,
            provider,
            req.channel_id,
        )
        .await,
        Ok(false)
    );
    for kind in [TurnKind::BackgroundTrigger, TurnKind::Foreground] {
        req.turn_kind = kind;
        assert!(
            intake(&shared, provider, &req, vec![], IntakeSource::Live)
                .await
                .is_none()
        );
    }
    assert_eq!(snapshot(&handle).await, before);
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn an_owner_channel_http_start_is_admitted_by_the_owner_pg() {
    use crate::services::discord::health::{
        HealthRegistry, HerdrReadyChannel, hold_busy_channel, inject_hook, register_inject_runtime,
    };
    use crate::services::discord::queue_io::input_owner::admission::{AdmissionState, status};
    use crate::services::discord::queue_io::input_owner::ingress;
    use crate::services::discord::queue_io::input_owner::routine::synthetic_original;
    use axum::body::{Body, to_bytes};
    use axum::http::{Method, Request};
    use tower::ServiceExt;

    let _root = TestRuntimeRootGuard::new();
    seed_generation();
    let channel = 7_272_582;
    let channel_id = ChannelId::new(channel);
    let _herdr = HerdrReadyChannel::claude(channel);
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    crate::db::agents::insert_agent_channels_for_tests(
        &pool,
        "owner-start-agent",
        Some(&channel.to_string()),
        None,
    )
    .await;
    let registry = std::sync::Arc::new(HealthRegistry::new());
    let shared = register_inject_runtime(&registry, &[channel], Some(pool.clone())).await;
    crate::services::discord::host_defer_gate::tests::map_channel(
        &shared,
        channel_id,
        "owner-start",
    )
    .await;
    let _held = hold_busy_channel(&shared, channel).await;
    let broadcast = crate::eventbus::new_broadcast();
    let buffer = crate::eventbus::spawn_batch_flusher(broadcast.clone());
    let app = crate::server::routes::api_router_with_pg(
        crate::config::Config::default(),
        broadcast,
        buffer,
        Some(registry),
        Some(pool.clone()),
    );
    let prompt = "start through the owner";
    let request = Request::builder()
        .method(Method::POST)
        .uri("/agents/owner-start-agent/turn/start")
        .header("content-type", "application/json")
        .extension(crate::server::routes::auth::loopback_peer())
        .body(Body::from(json!({ "prompt": prompt }).to_string()))
        .unwrap();
    let takes_start = || ingress::takes_start(&ProviderKind::Claude, channel);
    assert!(!takes_start());
    let response = ingress::DEFAULT_ADOPTION
        .scope((), async {
            ingress::ADOPTS
                .scope(false, async {
                    assert!(!takes_start());
                    let adopted = ingress::adopt(&shared, &ProviderKind::Claude, channel_id).await;
                    assert_eq!(adopted, Ok(false));
                })
                .await;
            assert!(!ingress::takes_start(&ProviderKind::Antigravity, channel));
            app.clone().oneshot(request).await.unwrap()
        })
        .await;
    assert!(!takes_start());
    let code = response.status();
    let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(code.is_success(), "{code} {body}");
    assert_eq!(body["status"], "accepted", "{body}");
    let turn_id = body["turn_id"].as_str().unwrap();
    let (_, ticket) = synthetic_original(turn_id, channel, prompt, 1).unwrap();
    assert_eq!(
        status(&shared.mailbox(channel_id), &ticket).await,
        Ok(AdmissionState::Committed)
    );
    assert!(inject_hook::started_inputs(channel).is_empty());
    drop(app);
    pool.close().await;
    db.drop().await;
}
