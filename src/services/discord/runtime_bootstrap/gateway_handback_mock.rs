use super::*;
use axum::extract::ws::{Message, WebSocketUpgrade};
use axum::response::IntoResponse;
use axum::{Json, Router, routing::get};

#[derive(Clone, Default)]
pub(super) struct Events {
    pub(super) ready: Arc<AtomicUsize>,
    pub(super) ready_at: Arc<std::sync::Mutex<Option<Instant>>>,
    pub(super) messages: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl serenity::EventHandler for Events {
    async fn ready(&self, _: serenity::Context, _: serenity::Ready) {
        *self.ready_at.lock().unwrap() = Some(Instant::now());
        self.ready.fetch_add(1, Ordering::SeqCst);
    }

    async fn message(&self, _: serenity::Context, _: serenity::Message) {
        self.messages.fetch_add(1, Ordering::SeqCst);
    }
}

async fn gateway(ws: WebSocketUpgrade) -> impl IntoResponse {
    ws.on_upgrade(|mut socket| async move {
        let hello = json!({"op": 10, "d": {"heartbeat_interval": 1000}});
        if socket
            .send(Message::Text(hello.to_string().into()))
            .await
            .is_err()
        {
            return;
        }
        let mut sequence = 0;
        while let Some(Ok(Message::Text(text))) = socket.recv().await {
            let frame: serde_json::Value = serde_json::from_str(&text).unwrap();
            let event = match frame["op"].as_u64() {
                Some(2) => {
                    sequence += 1;
                    json!({"op": 0, "s": sequence, "t": "READY", "d": {
                        "v": 10, "user": serenity::CurrentUser::default(), "guilds": [],
                        "session_id": "isolated-gateway", "resume_gateway_url": "ws://127.0.0.1:1",
                        "application": {"id": "1", "flags": 0}, "shard": [0, 1]
                    }})
                }
                Some(1) => {
                    if socket
                        .send(Message::Text(json!({"op": 11}).to_string().into()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                    sequence += 1;
                    let mut message = serenity::Message::default();
                    message.id = serenity::MessageId::new(sequence);
                    message.channel_id = serenity::ChannelId::new(1);
                    message.content = "gateway remains responsive".into();
                    json!({"op": 0, "s": sequence, "t": "MESSAGE_CREATE", "d": message})
                }
                _ => continue,
            };
            if socket
                .send(Message::Text(event.to_string().into()))
                .await
                .is_err()
            {
                break;
            }
        }
    })
}

pub(super) async fn client() -> (serenity::Client, Events, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let websocket = format!("ws://{address}/gateway");
    let gateway_url = websocket.clone();
    let app = Router::new().route("/gateway", get(gateway)).route(
        "/api/v10/gateway",
        get(move || {
            let url = gateway_url.clone();
            async move { Json(json!({"url": url})) }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let events = Events::default();
    let http = serenity::HttpBuilder::new("isolated-test-token")
        .proxy(format!("http://{address}"))
        .ratelimiter_disabled(true)
        .build();
    let client =
        serenity::ClientBuilder::new_with_http(http, serenity::GatewayIntents::DIRECT_MESSAGES)
            .event_handler(events.clone())
            .await
            .unwrap();
    *client.ws_url.lock().await = websocket;
    (client, events, server)
}

pub(super) async fn advance_lease_ticks(fixture: &Fixture, running: &Running, count: usize) {
    use crate::test_support::wait::poll_within;

    let pid = await_within(fixture.holder(), WAIT_CAP).await.unwrap();
    let query_start = || async {
        sqlx::query_scalar::<_, String>(
            "SELECT query_start::text FROM pg_stat_activity
             WHERE pid=$1 AND query='SELECT 1' AND state='idle'",
        )
        .bind(pid)
        .fetch_optional(&fixture.pool)
        .await
        .unwrap()
    };
    let mut previous = await_within(query_start(), WAIT_CAP).await;
    let messages = running.events.messages.load(Ordering::SeqCst);
    for _ in 0..count {
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(15)).await;
        // PostgreSQL and the mock websocket must run with real-time deadlines between ticks.
        tokio::time::resume();
        let stamp = poll_within(
            async || {
                query_start()
                    .await
                    .filter(|stamp| Some(stamp) != previous.as_ref())
                    .ok_or_else(|| format!("lease backend {pid} has not sent another keepalive"))
            },
            Duration::from_secs(5),
            "gateway lease keepalive",
        )
        .await
        .unwrap();
        previous = Some(stamp);
    }
    poll_within(
        async || {
            (running.events.messages.load(Ordering::SeqCst) > messages)
                .then_some(())
                .ok_or_else(|| "gateway did not dispatch a message".to_owned())
        },
        WAIT_CAP,
        "gateway dispatch during keepalive",
    )
    .await
    .unwrap();
}
