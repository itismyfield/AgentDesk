use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use adk_runtime::services::discord_http::HttpOutbound;
use axum::{Json, Router, extract::State, routing::post};
use serde_json::{Value, json};

use crate::domain::outbound::{
    DeliveryResult, DiscordOutboundPolicy, OutboundDelivery, OutboundIntent, OutboundTargetKey,
    first_raw_message_id,
};
use crate::services::discord::outbound::{
    install_engine_ports, outbound_fingerprint, outbound_full_fingerprint,
};

async fn create(State(posts): State<Arc<AtomicUsize>>, Json(_): Json<Value>) -> Json<Value> {
    let n = posts.fetch_add(1, Ordering::SeqCst) + 1;
    Json(json!({ "id": format!("{}", 9000 + n) }))
}

#[test]
fn outbound_fingerprint_preserves_part_boundaries_and_full_digest_prefix() {
    let left = ["ab", "c"];
    let right = ["a", "bc"];
    let full = outbound_full_fingerprint(&left);
    let short = outbound_fingerprint(&right);
    assert_eq!(
        full,
        "629c2f14f654f026086f2aefe1855533d0897f49df86a19073be17b237361b09"
    );
    assert_eq!(short, "aa795aa4bbb61179");
    assert_eq!(outbound_fingerprint(&left), &full[..16]);
    assert_ne!(short, &full[..16]);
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
            DiscordOutboundPolicy::review_notification(),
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
