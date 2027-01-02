use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use adk_runtime::services::discord_http::HttpOutbound;
use axum::{Json, Router, extract::State, routing::post};
use serde_json::{Value, json};

use crate::domain::outbound::{
    DeliveryResult, OutboundDelivery, OutboundIntent, OutboundPolicy, OutboundTargetKey,
    first_raw_message_id,
};
use crate::services::chat::outbound::install_engine_ports;

async fn create(State(posts): State<Arc<AtomicUsize>>, Json(_): Json<Value>) -> Json<Value> {
    let n = posts.fetch_add(1, Ordering::SeqCst) + 1;
    Json(json!({ "id": format!("{}", 9000 + n) }))
}

#[tokio::test(flavor = "current_thread")]
async fn same_intent_from_two_http_clients_posts_once_and_replays_the_receipt() {
    install_engine_ports();
    let posts = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route("/channels/{channel}/messages", post(create))
        .with_state(posts.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let correlation = format!("port-dedup:{}", uuid::Uuid::new_v4());
    let intent = || {
        OutboundIntent::new(
            correlation.clone(),
            "summary",
            "body",
            OutboundTargetKey::channel(4242),
            OutboundPolicy::review_notification(),
        )
    };
    let first = HttpOutbound::new(reqwest::Client::new(), "token-a", base.clone())
        .deliver(intent())
        .await;
    let second = HttpOutbound::new(reqwest::Client::new(), "token-b", base)
        .deliver(intent())
        .await;
    server.abort();

    let DeliveryResult::Sent { messages, .. } = first else {
        panic!("first delivery should post: {first:?}");
    };
    let DeliveryResult::Duplicate {
        existing_messages, ..
    } = second
    else {
        panic!("second delivery should replay the receipt: {second:?}");
    };
    assert_eq!(posts.load(Ordering::SeqCst), 1);
    assert_eq!(first_raw_message_id(&messages).as_deref(), Some("9001"));
    assert_eq!(
        first_raw_message_id(&existing_messages).as_deref(),
        Some("9001")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn neutral_notice_preserves_discord_wire_title_body_color_and_footer() {
    use std::sync::Mutex;

    install_engine_ports();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let app = Router::new()
        .route(
            "/channels/{channel}/messages",
            post(
                |State(bodies): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>| async move {
                    bodies.lock().unwrap().push(body);
                    Json(json!({"id":"9002"}))
                },
            ),
        )
        .with_state(bodies.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let intent = OutboundIntent::new(
        "neutral-card",
        "notice",
        "body",
        OutboundTargetKey::channel(4242),
        OutboundPolicy::direct(false),
    )
    .notice_with_footer("title", "marker");
    let result = HttpOutbound::new(reqwest::Client::new(), "test-token", base)
        .deliver(intent)
        .await;
    server.abort();
    assert!(matches!(result, DeliveryResult::Sent { .. }));
    let bodies = bodies.lock().unwrap();
    assert_eq!(bodies.len(), 1);
    assert_eq!(bodies[0]["content"], "");
    assert_eq!(
        bodies[0]["embeds"],
        json!([{"title":"title","description":"body","color":0x3498DB,"footer":{"text":"marker"}}])
    );
}

#[test]
fn queue_report_uses_messenger_post_url_instead_of_discord_path() {
    use crate::domain::ids::ChannelId;
    use crate::services::chat::actions::reports::queue_report;
    use crate::services::chat::shared_state::Messenger;
    use crate::services::chat::status::test_support::queued_at_generation;

    let messenger = Messenger {
        post_url: |_, channel, message| {
            format!(
                "https://example.invalid/posts/{channel}/{}",
                message.unwrap()
            )
        },
        ..crate::services::chat::messenger::DISCORD_MESSENGER
    };
    let queues =
        std::collections::HashMap::from([(ChannelId::new(7), vec![queued_at_generation(1000, 1)])]);
    let (report, _) = queue_report(&queues, false, Some(42), messenger.post_url, false);
    assert!(report.contains("https://example.invalid/posts/7/1000"));
    assert!(!report.contains("discord.com/channels/"));
}
