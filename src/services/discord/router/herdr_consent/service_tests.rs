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

