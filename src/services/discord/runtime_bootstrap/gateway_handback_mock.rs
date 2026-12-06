use super::*;
use axum::extract::ws::{Message, WebSocketUpgrade};
use axum::response::IntoResponse;
use axum::{Json, Router, routing::get};

pub(super) async fn advance_lease_keepalive() {
    // The lease interval is 15s. Resume before observing real PostgreSQL or gateway I/O.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(15)).await;
    tokio::time::resume();
}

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

async fn postgres_now(fixture: &Fixture) -> chrono::DateTime<chrono::Utc> {
    sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&fixture.pool)
        .await
        .unwrap()
}

async fn wait_for_keepalive(fixture: &Fixture, pid: i32, after: chrono::DateTime<chrono::Utc>) {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            assert_eq!(fixture.holder().await, Some(pid), "gateway holder changed");
            let stamp: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
                "SELECT query_start FROM pg_stat_activity
                 WHERE pid=$1 AND state='idle' AND query='SELECT 1' AND query_start > $2",
            )
            .bind(pid)
            .bind(after)
            .fetch_optional(&fixture.pool)
            .await
            .unwrap();
            if stamp.is_some() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("same holder completes a new keepalive");
}

pub(super) async fn observe_deferred_restart(fixture: &Fixture, backup: &Running) -> i32 {
    let pid = fixture.holder().await.expect("backup holds the lease");
    let started = Instant::now();
    backup.shared.restart.legacy_deferred_begin();
    let published = postgres_now(fixture).await;
    wait_for_keepalive(fixture, pid, published).await;
    eprintln!("cancelled drain observation: {:?}", started.elapsed());
    pid
}

// The current-thread tests can jump the lease clock. Keep the PG observations on real time.
async fn advance_keepalive_clock() {
    struct ResumeClock;
    impl Drop for ResumeClock {
        fn drop(&mut self) {
            tokio::time::resume();
        }
    }

    tokio::time::pause();
    let _resume = ResumeClock;
    tokio::time::advance(Duration::from_secs(15)).await;
}

pub(super) async fn observe_keepalives(fixture: &Fixture, count: usize) -> (i32, Instant) {
    let started = Instant::now();
    let pid = fixture.holder().await.expect("backup holds the lease");
    for _ in 0..count {
        let after = postgres_now(fixture).await;
        advance_keepalive_clock().await;
        wait_for_keepalive(fixture, pid, after).await;
    }
    (pid, started)
}

pub(super) async fn advance_lease_ticks(fixture: &Fixture, running: &Running, count: usize) {
    let messages = running.events.messages.load(Ordering::SeqCst);
    observe_keepalives(fixture, count).await;
    crate::test_support::wait::poll_within(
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

pub(super) async fn advance_to_handback(fixture: &Fixture, (pid, started): (i32, Instant)) {
    assert_eq!(
        fixture.holder().await,
        Some(pid),
        "backup holds until handback"
    );
    advance_keepalive_clock().await;
    fixture.unlock_observation().await;
    eprintln!("live waiter observation: {:?}", started.elapsed());
}

pub(super) async fn wait_for_handback_health(
    registry: &health::HealthRegistry,
    expected: &[String],
) {
    crate::test_support::wait::poll_within(
        async || {
            let reasons = handback_health(registry).await;
            if reasons == expected {
                Ok(())
            } else {
                Err(format!("expected {expected:?}, observed {reasons:?}"))
            }
        },
        Duration::from_secs(40),
        "published handback health",
    )
    .await
    .unwrap();
}
