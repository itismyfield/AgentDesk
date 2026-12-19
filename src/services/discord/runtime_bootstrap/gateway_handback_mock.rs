use super::*;
use axum::extract::ws::{Message, WebSocketUpgrade};
use axum::response::IntoResponse;
use axum::{Json, Router, routing::get};
use std::future::{Future, poll_fn};
use std::task::Poll;

use crate::services::discord::shared_state::gateway_lease_diagnostics::LeaseResult;

pub(super) async fn advance_lease_keepalive() {
    // The lease interval is 15s.
    advance_clock(Duration::from_secs(15)).await;
}

async fn advance_clock(by: Duration) {
    struct ResumeClock;
    impl Drop for ResumeClock {
        fn drop(&mut self) {
            tokio::time::resume();
        }
    }

    // Resume before observing real PostgreSQL or gateway I/O.
    tokio::time::pause();
    let _resume = ResumeClock;
    tokio::time::advance(by).await;
}

pub(super) async fn backup_after_handback_grace(fixture: &Fixture) -> Running {
    let shared =
        super::super::super::make_shared_data_for_tests_with_storage(Some(fixture.pool.clone()));
    let diagnostics = &shared.restart.gateway_lease_diagnostics;
    let mut breaker = fixture.breaker();
    let grace = Duration::from_secs(fixture.config.cluster.gateway_yield_grace_secs);
    let acquires = || {
        diagnostics
            .projection()
            .results
            .get(&LeaseResult::Acquired)
            .copied()
            .unwrap_or(0)
    };
    let started = tokio::time::Instant::now();
    let acquired = {
        let mut acquire = std::pin::pin!(fixture.acquire(&shared, &mut breaker));
        let waiting = await_within(
            poll_fn(|cx| {
                assert!(
                    acquire.as_mut().poll(cx).is_pending(),
                    "backup must first yield"
                );
                let status = diagnostics.projection();
                // The first holder snapshot completes in the same poll that parks at the grace timer.
                if status.results.contains_key(&LeaseResult::Waiting)
                    && status.snapshot_at.is_some()
                {
                    Poll::Ready(tokio::time::Instant::now())
                } else {
                    Poll::Pending
                }
            }),
            WAIT_CAP,
        )
        .await;

        // The grace deadline falls between these two observations plus the configured duration.
        let before = started + grace - Duration::from_millis(100);
        advance_clock(before.saturating_duration_since(tokio::time::Instant::now())).await;
        assert!(
            poll_fn(|cx| Poll::Ready(acquire.as_mut().poll(cx).is_pending())).await,
            "backup must still be waiting before grace expires"
        );
        assert_eq!(acquires(), 0, "no reacquisition before grace expires");
        assert!(
            fixture.holder().await.is_none(),
            "no PostgreSQL lease before grace expires"
        );

        let after = waiting + grace + Duration::from_millis(100);
        advance_clock(after.saturating_duration_since(tokio::time::Instant::now())).await;
        let GatewayLeaseOutcome::Proceed(Some(acquired)) = await_within(acquire, grace / 2).await
        else {
            panic!("backup acquires the lease after grace expires")
        };
        acquired
    };
    assert_eq!(acquires(), 1, "one reacquisition after grace expires");
    Running::start(shared, acquired, Some(breaker)).await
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

async fn postgres_now(fixture: &Fixture) -> chrono::DateTime<chrono::Utc> {
    sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&fixture.pool)
        .await
        .unwrap()
}

async fn wait_for_keepalive(fixture: &Fixture, pid: i32, after: chrono::DateTime<chrono::Utc>) {
    crate::test_support::wait::poll_within(
        async || {
            let stamp: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
                "SELECT query_start FROM pg_stat_activity
                 WHERE pid=$1 AND state='idle' AND query='SELECT 1' AND query_start > $2",
            )
            .bind(pid)
            .bind(after)
            .fetch_optional(&fixture.pool)
            .await
            .unwrap();
            stamp
                .map(|_| ())
                .ok_or_else(|| format!("holder {pid} has not kept its lease alive since {after}"))
        },
        Duration::from_secs(20),
        "gateway lease keepalive",
    )
    .await
    .unwrap();
    assert_eq!(fixture.holder().await, Some(pid), "gateway holder changed");
}

pub(super) async fn observe_deferred_restart(fixture: &Fixture, backup: &Running) -> i32 {
    let pid = fixture.holder().await.expect("backup holds the lease");
    let started = Instant::now();
    backup.shared.restart.legacy_deferred_begin();
    let published = postgres_now(fixture).await;
    advance_lease_keepalive().await;
    wait_for_keepalive(fixture, pid, published).await;
    eprintln!("cancelled drain observation: {:?}", started.elapsed());
    pid
}

pub(super) async fn observe_keepalives(fixture: &Fixture, count: usize) -> (i32, Instant) {
    let started = Instant::now();
    let pid = fixture.holder().await.expect("backup holds the lease");
    for _ in 0..count {
        let after = postgres_now(fixture).await;
        advance_lease_keepalive().await;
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
    advance_lease_keepalive().await;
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

    pub(super) fn handback_breaker_path(&self) -> std::path::PathBuf {
        self._root
            .path()
            .join("gateway_handback_breaker/claude-7465737467617465.json")
    }

    pub(super) fn hold_handbacks_until(&self, until: u64) -> Vec<u8> {
        let path = self.handback_breaker_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let state = json!({"pending": null, "empty": [], "activations": [], "suppress_until": until, "manual": false});
        let bytes = serde_json::to_vec(&state).unwrap();
        std::fs::write(path, &bytes).unwrap();
        bytes
    }

    pub(super) fn breaker_with_clock(
        &self,
        now: u64,
    ) -> (GatewayHandbackBreaker, Arc<std::sync::atomic::AtomicU64>) {
        let clock = Arc::new(std::sync::atomic::AtomicU64::new(now));
        let breaker_clock = clock.clone();
        let config = self.config.cluster.gateway_handback_breaker.clone();
        let breaker = GatewayHandbackBreaker::with_sources(
            "claude",
            TOKEN,
            Some(self._root.path().to_path_buf()),
            move || breaker_clock.load(Ordering::SeqCst),
            move || config.clone(),
        );
        (breaker, clock)
    }
}
