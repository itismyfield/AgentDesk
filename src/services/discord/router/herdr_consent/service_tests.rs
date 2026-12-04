use super::*;
use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
use serde_json::json;
use std::sync::atomic::Ordering;

fn component_fixture(custom_id: &str) -> serenity::ComponentInteraction {
    let message = discord_mock::user_message(940_487_400_000_041, "a card");
    serde_json::from_value(json!({
        "id":"940487400000042", "application_id":"940487400000003",
        "data":{"custom_id":custom_id,"component_type":2},
        "channel_id":discord_mock::CHANNEL_ID.to_string(),"token":"test-token","version":1,
        "message":message,"locale":"ko","entitlements":[],"attachment_size_limit":10485760,
        "user":message.author
    }))
    .expect("complete component fixture")
}

#[derive(Clone)]
struct InteractionHttp {
    calls: Arc<std::sync::Mutex<Vec<(String, serde_json::Value)>>>,
}
async fn interaction_http(
    axum::extract::State(state): axum::extract::State<InteractionHttp>,
    request: axum::http::Request<axum::body::Body>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let path = request.uri().path().to_owned();
    let method = request.method().clone();
    let bytes = axum::body::to_bytes(request.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    state
        .calls
        .lock()
        .unwrap()
        .push((path.clone(), body.clone()));
    if path.ends_with("/callback") {
        return axum::http::StatusCode::NO_CONTENT.into_response();
    }
    if method == axum::http::Method::GET && path.ends_with("/users/@me") {
        let mut user =
            serde_json::to_value(discord_mock::user_message(1, "fixture").author).unwrap();
        user["id"] = json!("940487400000003");
        user["bot"] = json!(true);
        return axum::Json(user).into_response();
    }
    if method == axum::http::Method::GET
        && path.ends_with(&format!("/channels/{}", discord_mock::CHANNEL_ID))
    {
        return axum::Json(json!({"id":discord_mock::CHANNEL_ID.to_string(),"type":0,"guild_id":"96326000999","name":"service-consent-cc","position":0,"permission_overwrites":[],"nsfw":false,"parent_id":null})).into_response();
    }
    let mut response = serde_json::to_value(discord_mock::user_message(
        940_487_400_000_051,
        "fixture reply",
    ))
    .unwrap();
    response["content"] = body.get("content").cloned().unwrap_or_default();
    if let Some(components) = body.get("components") {
        response["components"] = components.clone();
    }
    axum::Json(response).into_response()
}

#[tokio::test(flavor = "current_thread")]
async fn actual_component_owner_guard_precedes_store_for_allowed_allowall_and_missing_owner() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let _boot = session_hosts::force_for_test(Some("node"), &[(discord_mock::CHANNEL_ID, "node")])
        .with_mode(EndpointMode::UserDefault);
    let (_, gateway, gateway_server) =
        discord_mock::start(discord_mock::DiscordMockState::new()).await;
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new()
        .fallback(interaction_http)
        .with_state(InteractionHttp {
            calls: calls.clone(),
        });
    let http_server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let ctx = discord_mock::serenity_context(proxy, gateway).await;
    ctx.http.set_application_id(serenity::ApplicationId::new(
        ctx.cache.current_user().id.get(),
    ));
    let shared = crate::services::discord::make_shared_data_for_tests();
    let data = Data {
        shared: shared.clone(),
        token: "test-token".into(),
        provider: ProviderKind::Claude,
    };
    let component = component_fixture("hresume:v1:owner_guard_fixture:yes");
    let reads = STORE_READS.load(Ordering::SeqCst);
    for (owner, allow_all, listed) in [
        (Some(111), false, true),
        (Some(111), true, false),
        (None, true, true),
    ] {
        {
            let mut settings = shared.settings.write().await;
            settings.owner_user_id = owner;
            settings.allow_all_users = allow_all;
            settings.allowed_user_ids = if listed {
                vec![component.user.id.get()]
            } else {
                Vec::new()
            };
        }
        let event = serenity::FullEvent::InteractionCreate {
            interaction: serenity::Interaction::Component(component.clone()),
        };
        assert!(
            super::super::handle_event(&ctx, &event, &data)
                .await
                .is_ok(),
            "recognized UserDefault card must ACK and reject a non-owner without running apply"
        );
        assert_eq!(
            STORE_READS.load(Ordering::SeqCst),
            reads,
            "check_owner must precede consent store/nonce lookup even for allowed and allow-all users"
        );
    }
    let calls = calls.lock().unwrap();
    let callbacks: Vec<_> = calls
        .iter()
        .filter(|(path, _)| path.ends_with("/callback"))
        .collect();
    assert_eq!(
        callbacks.len(),
        3,
        "recognized clicks must receive a quick ACK"
    );
    assert!(
        callbacks.iter().all(|(_, body)| body["type"] == 6),
        "ACK must precede work without replacing the card"
    );
    assert!(
        !root.path().join("runtime/herdr_policy").exists(),
        "denied owner decisions must create no policy files"
    );
    assert!(
        !calls.iter().any(|(path, _)| path.contains("/channels/")),
        "owner denial must not send cards, modify config or launch sessions"
    );
    drop(calls);
    http_server.abort();
    gateway_server.abort();
}

struct ScopedPeer(Option<Arc<dyn PeerSource>>);
impl Drop for ScopedPeer {
    fn drop(&mut self) {
        TEST_SOURCE.with(|source| *source.borrow_mut() = self.0.take());
    }
}

#[test]
fn consent_card_ids_carry_only_an_opaque_nonce() {
    for id in ["hresume:v1:nonce_123:yes", "hresume:v1:nonce_123:no"] {
        let click = consent::card::parse(id).expect("valid consent click");
        assert_eq!(click.nonce, "nonce_123");
    }
    for id in [
        "hresume:v1:/home/me/config.toml:yes",
        "hresume:v1:nonce:yes:extra",
        "hresume:v1:nonce:maybe",
    ] {
        assert!(
            consent::card::parse(id).is_none(),
            "custom IDs must not accept a path or arbitrary action"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn actual_component_rejects_stale_nonce_and_wrong_message_before_peer_or_apply() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let _boot = session_hosts::force_for_test(Some("node"), &[(discord_mock::CHANNEL_ID, "node")])
        .with_mode(EndpointMode::UserDefault);
    let (_, gateway, gateway_server) =
        discord_mock::start(discord_mock::DiscordMockState::new()).await;
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new()
        .fallback(interaction_http)
        .with_state(InteractionHttp {
            calls: calls.clone(),
        });
    let http_server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let ctx = discord_mock::serenity_context(proxy, gateway).await;
    ctx.http.set_application_id(serenity::ApplicationId::new(
        ctx.cache.current_user().id.get(),
    ));
    let shared = crate::services::discord::make_shared_data_for_tests();
    let mut clicked = component_fixture("hresume:v1:stale_nonce:yes");
    let actor = clicked.user.id.get();
    shared.settings.write().await.owner_user_id = Some(actor);
    let data = Data {
        shared,
        token: "test-token".into(),
        provider: ProviderKind::Claude,
    };
    let config = root.path().join("config.toml");
    let snapshot = store()
        .hold(
            consent::Question {
                key: consent::ConsentKey {
                    node: "node".into(),
                    user: unsafe { libc::geteuid() },
                    socket: "/adk/herdr/agentdesk.sock".into(),
                    named_session: "agentdesk".into(),
                    config: config.clone(),
                    target: config,
                },
                preview: consent::Preview {
                    revision: 1,
                    witness: crate::services::session_host::ServerWitness::for_test(777),
                    target_hash: [1; 32],
                    chain_hash: [2; 32],
                    checker_hash: [3; 32],
                },
                owner: actor,
                bot: ctx.cache.current_user().id.get(),
                provider: "claude".into(),
                channel: clicked.channel_id.get(),
                message: clicked.message.id.get() + 1,
                intent: consent::IntentRef {
                    store: "mailbox".into(),
                    id: "123:0".into(),
                    provider: "claude".into(),
                    channel: clicked.channel_id.get(),
                    source_message: 123,
                    fifo: 0,
                },
            },
            now(),
        )
        .unwrap()
        .into_consent();
    clicked.message.author.id = serenity::UserId::new(snapshot.bot);
    for custom in [
        "hresume:v1:stale_nonce:yes".to_string(),
        format!("hresume:v1:{}:yes", snapshot.nonce),
    ] {
        clicked.data.custom_id = custom;
        let result = super::component(&ctx, &clicked, &data).await;
        assert!(
            matches!(result, Ok(true)),
            "stale card rejection must complete without peer access: {result:?}"
        );
    }
    assert_eq!(
        store().load(&snapshot.key).unwrap(),
        Some(snapshot),
        "stale nonce and wrong-message clicks must preserve the exact pending consent"
    );
    {
        let calls = calls.lock().unwrap();
        let replies: Vec<_> = calls
            .iter()
            .filter(|(path, _)| path.contains("/webhooks/"))
            .collect();
        assert_eq!(
            replies.len(),
            2,
            "each stale click needs an explicit refusal"
        );
        assert!(
            replies[0].1["content"]
                .as_str()
                .unwrap()
                .contains("stale or missing"),
            "nonce lookup must refuse a stale nonce before selecting a record"
        );
        assert!(
            replies[1].1["content"]
                .as_str()
                .unwrap()
                .contains("identity changed"),
            "a correct nonce must not authorize a different message"
        );
        assert!(
            !calls
                .iter()
                .any(|(path, _)| path.contains("/channels/") || path.contains("/users/")),
            "stale clicks must perform zero card, owner-probe and launch requests"
        );
    }
    let records_before = store().load_all().unwrap();
    let extra_channel = discord_mock::CHANNEL_ID + 100;
    {
        let _channels = session_hosts::force_for_test(
            Some("node"),
            &[(discord_mock::CHANNEL_ID, "node"), (extra_channel, "node")],
        )
        .with_mode(EndpointMode::UserDefault);
        let mut crossed = clicked.clone();
        crossed.channel_id = serenity::ChannelId::new(extra_channel);
        crossed.message.channel_id = crossed.channel_id;
        crossed.message.id = serenity::MessageId::new(940_487_400_000_042);
        assert!(
            matches!(super::component(&ctx, &crossed, &data).await, Ok(true)),
            "a valid nonce copied into another mapped channel must be explicitly refused"
        );
        let last = calls.lock().unwrap().last().unwrap().1["content"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            last.contains("identity changed"),
            "another channel must fail the card identity guard before peer or apply"
        );
    }
    assert_eq!(
        store().load_all().unwrap(),
        records_before,
        "cross-channel card reuse must preserve every original consent and custody reference"
    );
    let before_remote = STORE_READS.load(Ordering::SeqCst);
    let before_remote_calls = calls.lock().unwrap().len();
    {
        let _remote = session_hosts::force_for_test(
            Some("node"),
            &[(discord_mock::CHANNEL_ID, "remote-node")],
        )
        .with_mode(EndpointMode::UserDefault);
        assert!(
            matches!(super::component(&ctx, &clicked, &data).await, Ok(true)),
            "remote consent must ACK and refuse without dispatching apply"
        );
    }
    assert_eq!(
        STORE_READS.load(Ordering::SeqCst),
        before_remote,
        "remote consent must refuse before store, checker, apply or release"
    );
    assert_eq!(
        store().load_all().unwrap(),
        records_before,
        "remote consent must preserve every original consent and custody reference"
    );
    let remote_guard = calls.lock().unwrap();
    let remote_calls = &remote_guard[before_remote_calls..];
    assert_eq!(
        remote_calls.len(),
        2,
        "remote consent may only ACK and send the execution-node instruction"
    );
    assert!(remote_calls[0].0.ends_with("/callback"));
    let instruction = remote_calls[1].1["content"].as_str().unwrap();
    assert!(
        instruction.contains("실행 노드 remote-node의 gateway에서 !herdr consent retry")
            && instruction.contains("현재 gateway는 원격 apply와 입력 해제를 전달하지 않습니다"),
        "remote consent must name the real execution node and explain that this gateway cannot apply or release remotely"
    );
    assert!(
        !remote_calls
            .iter()
            .any(|(path, _)| path.contains("/channels/") || path.contains("/users/")),
        "remote consent must perform zero card, owner-probe and launch requests"
    );
    drop(remote_guard);
    http_server.abort();
    gateway_server.abort();
}

// Real boot recovery: one channel's queue merge is held at boot and settles on its retry.
#[tokio::test(flavor = "current_thread")]
async fn actual_held_boot_channel_replays_only_its_applied_consent_once_after_merge() {
    use crate::services::discord::{IdleQueueKickoffChannelOutcome, queue_io};
    use crate::services::turn_orchestrator::{
        Intervention, InterventionMode, QueuePersistenceContext,
    };
    let runtime = tempfile::tempdir().unwrap();
    let _runtime = crate::config::set_agentdesk_root_for_test(runtime.path());
    let (held, open) = (940_487_400_000_201_u64, 940_487_400_000_202_u64);
    let agents: String = [held, open]
        .iter()
        .map(|id| format!("  - id: consent-{id}\n    name: consent-{id}\n    provider: claude\n    channels:\n      claude:\n        id: \"{id}\"\n        name: consent-{id}\n"))
        .collect();
    let config = crate::runtime_layout::config_file_path(runtime.path());
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, format!("server:\n  port: 8791\nagents:\n{agents}")).unwrap();
    let _boot = session_hosts::force_for_test(Some("node"), &[(held, "node"), (open, "node")])
        .with_mode(EndpointMode::UserDefault);
    let (config_dir, peer) = preview::test_support::fixture("printf 'config: ok\\n'");
    peer.0.lock().unwrap().witness.socket = "/adk/herdr/agentdesk.sock".into();
    let previous = TEST_SOURCE.with(|source| source.replace(Some(peer.clone())));
    let _peer = ScopedPeer(previous);
    let token = consent::Preview {
        revision: 1,
        witness: peer.snapshot().unwrap().witness,
        target_hash: [1; 32],
        chain_hash: [2; 32],
        checker_hash: [3; 32],
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let app = axum::Router::new()
        .fallback(interaction_http)
        .with_state(InteractionHttp {
            calls: calls.clone(),
        });
    let http_server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = Arc::new(
        serenity::HttpBuilder::new("test-token")
            .proxy(proxy)
            .ratelimiter_disabled(true)
            .build(),
    );
    let shared = crate::services::discord::make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let mut cards = std::collections::BTreeMap::new();
    for channel in [held, open] {
        let source = channel + 1_000;
        let path = config_dir.path().join(format!("{source}.toml"));
        let pending = store()
            .hold(
                consent::Question {
                    key: consent::ConsentKey {
                        node: "node".into(),
                        user: unsafe { libc::geteuid() },
                        socket: "/adk/herdr/agentdesk.sock".into(),
                        named_session: "agentdesk".into(),
                        config: path.clone(),
                        target: path,
                    },
                    preview: token.clone(),
                    owner: 1,
                    bot: 940_487_400_000_003,
                    provider: "claude".into(),
                    channel,
                    message: source + 100,
                    intent: consent::IntentRef {
                        store: "mailbox".into(),
                        id: format!("{source}:17"),
                        provider: "claude".into(),
                        channel,
                        source_message: source,
                        fifo: 17,
                    },
                },
                now(),
            )
            .unwrap()
            .into_consent();
        let accepted = store().decide_for_test(&pending, 1, true, now()).unwrap();
        let applied = store()
            .record_apply_for_test(
                &accepted,
                consent::ApplyResult {
                    before: Some([1; 32]),
                    after: Some([4; 32]),
                    backup: None,
                    detail: None,
                },
            )
            .unwrap();
        cards.insert(channel, (applied.key, source + 100));
        let source = serenity::MessageId::new(source);
        crate::services::turn_orchestrator::save_channel_queue(
            &provider,
            &shared.token_hash,
            serenity::ChannelId::new(channel),
            &[Intervention {
                author_id: serenity::UserId::new(1),
                author_is_bot: false,
                message_id: source,
                queued_generation: 17,
                source_message_ids: vec![source],
                source_message_queued_generations: Vec::new(),
                source_text_segments: Vec::new(),
                text: format!("original {source}"),
                mode: InterventionMode::Soft,
                created_at: std::time::Instant::now(),
                reply_context: None,
                has_reply_boundary: false,
                merge_consecutive: false,
                pending_uploads: Vec::new(),
            }],
            None,
        )
        .unwrap();
    }
    let effects = Arc::new(std::sync::Mutex::new(std::collections::BTreeMap::new()));
    let observed = effects.clone();
    // Only the consent wake runs a payload; other kicks stand in for admission holding it.
    let _executor = queue_io::set_idle_queue_kick_hook_for_tests(Arc::new(
        move |shared, provider, channel, reason| {
            let observed = observed.clone();
            Box::pin(async move {
                if reason != "herdr_consent_release" {
                    return Some(IdleQueueKickoffChannelOutcome { started: false });
                }
                let context = QueuePersistenceContext::new(&provider, &shared.token_hash, None);
                let taken = shared.mailbox(channel).take_next_soft(context).await;
                if let Some(item) = taken.intervention {
                    let lease = taken.dispatch_lease.expect("original lease");
                    crate::services::discord::mailbox_abandon_unclaimed_dispatch_after_success(
                        &shared,
                        &provider,
                        channel,
                        item.message_id,
                        lease,
                    )
                    .await;
                    *observed
                        .lock()
                        .unwrap()
                        .entry(item.message_id.get())
                        .or_insert(0_u32) += 1;
                }
                Some(IdleQueueKickoffChannelOutcome { started: true })
            })
        },
    ));
    let queue_file = crate::services::discord::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join("claude")
        .join(&shared.token_hash)
        .join(format!("{held}.json"));
    let valid = std::fs::read(&queue_file).unwrap();
    // The held channel's file tears after boot read it, so only its merge fails.
    let settings = shared.settings.write().await;
    let boot = tokio::spawn({
        let (http, shared, provider) = (http.clone(), shared.clone(), provider.clone());
        async move {
            crate::services::discord::runtime_bootstrap::restore_queued_and_inflight_for_tests(
                &http, &shared, &provider,
            )
            .await
        }
    });
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    std::fs::write(&queue_file, br#"[{"message_id": 1, "te"#).unwrap();
    drop(settings);
    boot.await.unwrap();
    let replays = |channel: u64| {
        let card = format!("/messages/{}", cards[&channel].1);
        calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(path, _)| path.ends_with(&card))
            .count()
    };
    let ran = |channel: u64| {
        let source = channel + 1_000;
        effects.lock().unwrap().get(&source).copied().unwrap_or(0)
    };
    assert_eq!(
        (replays(open), ran(open), replays(held), ran(held)),
        (1, 1, 0, 0),
        "boot_replays_open_channel_and_skips_held_channel_contract"
    );
    std::fs::write(&queue_file, &valid).unwrap();
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(5)).await;
    tokio::time::resume();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while replays(held) == 0 && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let settled = store().load(&cards[&held].0).unwrap().unwrap();
    assert_eq!(
        (replays(held), ran(held), settled.settlements.len()),
        (1, 1, 1),
        "held_channel_merge_replays_its_applied_consent_once_contract"
    );
    let again = super::startup::restore_only(&http, &shared, &provider, held).await;
    assert!(again.is_ok(), "{again:?}");
    assert_eq!(
        (replays(open), ran(open), replays(held), ran(held)),
        (1, 1, 1, 1),
        "held_replay_never_repeats_open_or_already_replayed_consents_contract"
    );
    http_server.abort();
}

