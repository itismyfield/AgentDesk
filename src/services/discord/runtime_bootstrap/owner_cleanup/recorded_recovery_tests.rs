use super::*;
use crate::services::discord::{
    make_shared_data_for_tests, outbound::o_writer_io::GatewayPort, rest_for_test,
};
use crate::services::tui_o::shadow::tap::TuiOConfig;
use crate::services::tui_o::writer::agy_delivery::{DONE_FOOTER, replay_test_support::Scenario};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;

const DESTINATION: u64 = 8339401;

async fn restart(body: &str, sent_footer: bool) {
    let root = crate::config::TestRuntimeRootGuard::new();
    assert!(!crate::services::agy_acp::ENABLED.load(Ordering::Relaxed));
    let turn = Scenario::new(root.path(), DESTINATION, 8339402, body, None);
    let posts = Arc::new(Mutex::new(Vec::new()));
    let seen = posts.clone();
    let server = axum::Router::new().fallback(axum::routing::any(move |method: axum::http::Method, uri: axum::http::Uri, bytes: axum::body::Bytes| {
        let seen = seen.clone();
        async move {
            let author = json!({"id":"42","username":"bot","discriminator":"0001","bot":true,"avatar":null});
            if uri.path().ends_with("/users/@me") {
                return axum::Json(author);
            }
            assert!(uri.path().ends_with(&format!("/channels/{DESTINATION}/messages")));
            let mut posts = seen.lock().unwrap();
            let mut message = json!({
                "id":"8000", "channel_id":DESTINATION.to_string(),"content":"prior",
                "author":author,"timestamp":"2026-11-02T00:00:00+00:00","edited_timestamp":null,
                "tts":false,"mention_everyone":false,"mentions":[],"mention_roles":[],
                "attachments":[],"embeds":[],"pinned":false,"type":0
            });
            if method == axum::http::Method::GET {
                return axum::Json(json!([message]));
            }
            assert_eq!(method, axum::http::Method::POST);
            let payload: Value = serde_json::from_slice(&bytes).unwrap();
            posts.push(payload["content"].as_str().unwrap().to_owned());
            message["content"] = payload["content"].clone();
            message["embeds"] = payload["embeds"].clone();
            message["id"] = json!((9000 + posts.len()).to_string());
            axum::Json(message)
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http = Arc::new(
        serenity::HttpBuilder::new("test-token")
            .proxy(format!("http://{}", listener.local_addr().unwrap()))
            .ratelimiter_disabled(true)
            .build(),
    );
    let task = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
    let port = GatewayPort::new(http.clone(), 42);
    let mut expected: Vec<_> = turn.plan.body.iter().map(|p| p.payload.clone()).collect();
    assert!(sent_footer || expected.len() > 1);
    turn.prepare(&port).await;
    for _ in 1..(expected.len() * 2 + if sent_footer { 3 } else { 0 }) {
        assert!(turn.advance(&port).await);
    }
    if sent_footer {
        expected.push(DONE_FOOTER.into());
    }
    assert_eq!(*posts.lock().unwrap(), expected);
    drop(port);
    let _rest = rest_for_test(http);
    let provider = ProviderKind::Antigravity;
    let mut shared = make_shared_data_for_tests();
    Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
    let gate = crate::services::tui_o::ownership::gate(provider.as_str());
    gate.acquired();
    super::super::owner_execution::prepare(&provider, None).await;
    start_recorded(&shared, &provider)
        .expect("boot found a pending journal")
        .await
        .unwrap();
    assert!(start_recorded(&shared, &provider).is_none());
    gate.lost();
    if !sent_footer {
        expected.push(DONE_FOOTER.into());
    }
    assert_eq!(
        posts.lock().unwrap().len(),
        expected.len(),
        "only the outstanding footer may be sent"
    );
    assert_eq!(
        *posts.lock().unwrap(),
        expected,
        "only the outstanding footer may be sent"
    );
    assert!(turn.complete(), "rowless delivery was never resumed");
    task.abort();
}

#[tokio::test]
async fn discover_orphan_journal_with_real_port() {
    restart("already posted", true).await;
}

#[tokio::test]
async fn restart_after_long_send_debt_clear_before_terminal_mirror_does_not_repost() {
    restart(&"긴 답입니다.\n".repeat(750), false).await;
}

#[tokio::test]
async fn acp_off_without_journals_preserves_existing_provider_routes() {
    use crate::services::discord::krx_tui_o_test_host::repost_io_support::Mock;
    use crate::services::tui_o::cutover::intake_route::{IntakeRoute, route};
    let root = crate::config::TestRuntimeRootGuard::new();
    let mock = Mock::start(vec![]).await;
    let _rest = rest_for_test(Arc::new(
        serenity::HttpBuilder::new("test-token")
            .proxy(mock.base.clone())
            .ratelimiter_disabled(true)
            .build(),
    ));
    assert!(!crate::services::agy_acp::ENABLED.load(Ordering::Relaxed));
    for provider in [
        ProviderKind::Antigravity,
        ProviderKind::Claude,
        ProviderKind::Codex,
    ] {
        let mut shared = make_shared_data_for_tests();
        Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
        assert_eq!(
            route(provider.as_str(), DESTINATION),
            IntakeRoute::Unselected
        );
        super::super::owner_execution::prepare(&provider, None).await;
        refresh_writers(&shared, &provider, Some(&TuiOConfig::default())).await;
        assert_eq!(
            route(provider.as_str(), DESTINATION),
            IntakeRoute::Unselected
        );
        assert!(shared.mailbox_peek(ChannelId::new(DESTINATION)).is_none());
    }
    assert!(mock.requests().is_empty());
    assert!(!root.path().join("o_store").exists());
}
