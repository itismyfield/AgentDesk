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

impl Fixture {
    pub(super) async fn backup_with_breaker(&self, mut breaker: GatewayHandbackBreaker) -> Running {
        let shared =
            super::super::super::make_shared_data_for_tests_with_storage(Some(self.pool.clone()));
        let GatewayLeaseOutcome::Proceed(Some(acquired)) =
            self.acquire(&shared, &mut breaker).await
        else {
            panic!("backup acquires lease")
        };
        Running::start(shared, acquired, Some(breaker)).await
    }

    pub(super) fn hold_handbacks_until(&self, until: u64) -> Vec<u8> {
        let path = self
            ._root
            .path()
            .join("gateway_handback_breaker/claude-7465737467617465.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let state = json!({"pending": null, "empty": [], "activations": [], "suppress_until": until, "manual": false});
        let bytes = serde_json::to_vec(&state).unwrap();
        std::fs::write(path, &bytes).unwrap();
        bytes
    }

    pub(super) async fn backup_during_hold(
        &self,
        expires: u64,
    ) -> (Running, Arc<std::sync::atomic::AtomicU64>) {
        let clock = Arc::new(std::sync::atomic::AtomicU64::new(expires - 1));
        let breaker_clock = clock.clone();
        let config = self.config.cluster.gateway_handback_breaker.clone();
        self.hold_handbacks_until(expires);
        let breaker = GatewayHandbackBreaker::with_sources(
            "claude",
            TOKEN,
            Some(self._root.path().to_path_buf()),
            move || breaker_clock.load(Ordering::SeqCst),
            move || config.clone(),
        );
        (self.backup_with_breaker(breaker).await, clock)
    }
}

pub(super) async fn advance_timed_hold_keepalive() {
    // Advance just one lease interval. PostgreSQL observations use the running clock.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(15)).await;
    tokio::time::resume();
}
