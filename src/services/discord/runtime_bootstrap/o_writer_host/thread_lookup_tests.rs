use super::*;
use crate::services::tui_o::channel_policy::BootChannels;
use crate::services::tui_o::cutover::test_override;

fn shared() -> Arc<SharedData> {
    run_bot_build_shared_data(
        DiscordBotSettings::default(),
        &ProviderKind::Antigravity,
        RuntimeServices {
            initial_skills: Vec::new(),
            token_hash: "thread-lookup-fixture".into(),
            api_port: 9,
            health_registry: Arc::new(health::HealthRegistry::new()),
            pg_pool: None,
        },
        ProcessLifecycleCounters {
            global_active: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            global_finalizing: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            shutdown_remaining: Arc::new(std::sync::atomic::AtomicUsize::new(1)),
        },
        RestoredSessionState {
            model_overrides: &[],
            fast_mode_channels: &[],
        },
    )
}

#[tokio::test]
async fn gateway_without_shadow_does_not_install_a_lookup() {
    let _lookups = test_override::force_channel_lookups();
    spawn(&shared(), &ProviderKind::Antigravity, None, false);
    assert!(test_override::channel_lookup_providers().is_empty());
}

#[tokio::test]
async fn gateway_with_a_selected_agy_channel_installs_its_lookup() {
    let config = serde_json::json!({"server": {}, "agents": [{"id": "agy", "name": "AGY",
        "channels": {"agy": {"id": "41"}}}]});
    let config = serde_json::from_value(config).unwrap();
    let _boot = test_override::force_boot(BootChannels::validate(&config).unwrap());
    let _lookups = test_override::force_channel_lookups();
    spawn(&shared(), &ProviderKind::Antigravity, None, false);
    assert_eq!(test_override::channel_lookup_providers(), ["antigravity"]);
}

#[derive(Default)]
struct RestLoad {
    in_flight: usize,
    peak: usize,
    identity: usize,
    arrivals: Vec<std::time::Instant>,
}

struct InFlight(Arc<std::sync::Mutex<RestLoad>>);

impl InFlight {
    fn enter(load: &Arc<std::sync::Mutex<RestLoad>>) -> Self {
        let mut seen = load.lock().unwrap();
        seen.in_flight += 1;
        seen.peak = seen.peak.max(seen.in_flight);
        seen.arrivals.push(std::time::Instant::now());
        Self(Arc::clone(load))
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.lock().unwrap().in_flight -= 1;
    }
}

async fn slow_discord() -> (Arc<serenity::Http>, Arc<std::sync::Mutex<RestLoad>>) {
    use axum::response::IntoResponse;
    let load = Arc::new(std::sync::Mutex::new(RestLoad::default()));
    let seen = Arc::clone(&load);
    let bot = format!("Bot i10742-boot-cap-{}", std::process::id());
    let http = serenity::HttpBuilder::new(&bot);
    let serve = move |uri: axum::http::Uri, headers: axum::http::HeaderMap| {
        let load = Arc::clone(&seen);
        let own = headers
            .get("authorization")
            .is_some_and(|sent| sent == bot.as_str());
        async move {
            if !own {
                return axum::http::StatusCode::NOT_FOUND.into_response();
            }
            let _in_flight = InFlight::enter(&load);
            let path = uri.path();
            let slow = path.contains("/guilds/");
            tokio::time::sleep(Duration::from_millis(if slow { 400 } else { 150 })).await;
            let user = serde_json::json!({"id": "10742", "username": "owner",
                "discriminator": "0001", "avatar": null, "bot": true});
            let body = if path.ends_with("/users/@me") {
                load.lock().unwrap().identity += 1;
                user
            } else if path.ends_with("/messages") {
                serde_json::json!([])
            } else if path.contains("/messages/") {
                return axum::http::StatusCode::NOT_FOUND.into_response();
            } else if path.contains("/members/") {
                serde_json::json!({"user": user, "roles": [], "joined_at": null,
                    "deaf": false, "mute": false, "flags": 0})
            } else if slow {
                serde_json::json!({"id": "1074200", "name": "agy", "owner_id": "10742",
                    "verification_level": 0, "default_message_notifications": 0,
                    "explicit_content_filter": 0, "roles": [], "emojis": [], "features": [],
                    "mfa_level": 0, "system_channel_flags": 0, "premium_tier": 0,
                    "preferred_locale": "en-US", "nsfw_level": 0, "stickers": [],
                    "premium_progress_bar_enabled": false})
            } else {
                serde_json::json!({"id": path.rsplit('/').next(), "type": 0, "name": "agy",
                    "guild_id": "1074200", "position": 0, "permission_overwrites": []})
            };
            axum::Json(body).into_response()
        }
    };
    let app = axum::Router::new().fallback(axum::routing::any(serve));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = http.proxy(origin).ratelimiter_disabled(true).build();
    (Arc::new(http), load)
}

#[tokio::test]
async fn i10742_many_thread_boot_stays_under_one_discord_request_cap() {
    use crate::services::discord::{http::channel_message_value, shared_state::test_rest};
    use crate::services::tui_o::writer::DiscordPort;

    const THREADS: u64 = 60;
    let first = serenity::MessageId::new(1);
    let (http, load) = slow_discord().await;
    let _rest = test_rest::install(Arc::clone(&http));
    let shared = shared();

    let boots = (1..=THREADS).map(|thread| {
        let port = GatewayPort::new(Arc::clone(&http), 10742);
        let (http, shared) = (Arc::clone(&http), Arc::clone(&shared));
        async move {
            assert!(prepare_owner_rest(&shared).await);
            assert!(port.history_after(thread, 1).await.unwrap().is_empty());
            assert!(port.message(thread, 1).await.unwrap().is_none());
            let card = channel_message_value(&http, ChannelId::new(thread), first).await;
            assert!(card.is_err());
        }
    });
    futures::future::join_all(boots).await;

    let load = load.lock().unwrap();
    let busiest_second = (load.arrivals.iter())
        .map(|start| {
            let window = *start..*start + Duration::from_secs(1);
            let within = load.arrivals.iter().filter(|at| window.contains(*at));
            within.count()
        })
        .max()
        .unwrap();
    let measured = format!(
        "requests={} peak={} busiest_second={busiest_second} identity={}",
        load.arrivals.len(),
        load.peak,
        load.identity
    );
    println!("{measured}");
    assert!(
        load.peak <= 10 && busiest_second <= 50 && load.identity == 1,
        "{measured}"
    );
}

#[tokio::test]
async fn i10742_late_wakeup_keeps_discord_request_starts_spaced() {
    let (http, load) = slow_discord().await;
    let reads = (1..=6).map(|channel| {
        let http = &http;
        admitted(async move {
            let started = std::time::Instant::now();
            http.get_channel(ChannelId::new(channel)).await.unwrap();
            started
        })
    });
    let batch = futures::future::join_all(reads);
    tokio::pin!(batch);
    assert!(futures::poll!(&mut batch).is_pending());
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut starts = batch.await;

    assert_eq!(load.lock().unwrap().arrivals.len(), 6);
    starts.sort_unstable();
    for pair in starts.windows(2) {
        let gap = pair[1] - pair[0];
        assert!(gap >= Duration::from_millis(24), "request gap={gap:?}");
    }
}

#[tokio::test]
async fn i10742_a_request_that_is_not_polled_does_not_stop_the_others() {
    let held = futures::future::join_all((0..2).map(|_| admitted(async {})));
    tokio::pin!(held);
    assert!(futures::poll!(&mut held).is_pending());
    let other = tokio::time::timeout(Duration::from_secs(2), admitted(async {})).await;
    assert!(
        other.is_ok(),
        "an unpolled request stopped every other Discord request"
    );
    held.await;
}

#[tokio::test]
async fn i10742_agy_permission_checks_count_each_discord_request() {
    use crate::services::tui_o::writer::{agy_delivery::Transport, confirm};

    let (http, load) = slow_discord().await;
    let port = GatewayPort::new(http, 10742);
    let checks = (1..=8).map(|thread| confirm::bounded(port.check_history_access(thread)));
    let checks = futures::future::join_all(checks).await;

    assert!(checks.iter().all(Result::is_ok), "{checks:?}");
    let load = load.lock().unwrap();
    assert_eq!(load.arrivals.len(), 24);
    assert!(load.peak <= 10, "peak={}", load.peak);
}

#[tokio::test(start_paused = true)]
async fn i10742_slow_requests_keep_their_slot_and_queueing_is_not_a_read_timeout() {
    use crate::services::tui_o::writer::confirm;
    use adk_runtime::services::discord_http::admitted;

    let load = Arc::new(std::sync::Mutex::new(RestLoad::default()));
    let request = |seconds| {
        let load = Arc::clone(&load);
        admitted(async move {
            let _in_flight = InFlight::enter(&load);
            tokio::time::sleep(Duration::from_secs(seconds)).await;
        })
    };
    futures::future::join_all((0..11).map(|_| request(12))).await;
    let peak = load.lock().unwrap().peak;
    assert!(peak <= 10, "peak={peak}");

    let reads = (0..30).map(|_| async { confirm::bounded(async { Ok(request(3).await) }).await });
    let reads = futures::future::join_all(reads).await;

    assert!(reads.iter().all(Result::is_ok), "{reads:?}");
}

#[tokio::test(start_paused = true)]
async fn i10742_a_read_holding_a_slot_times_out_while_its_sibling_queues() {
    use crate::services::tui_o::writer::confirm;
    use adk_runtime::services::discord_http::admitted;

    let request = |seconds| admitted(tokio::time::sleep(Duration::from_secs(seconds)));
    let read = confirm::bounded(async {
        let sibling = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            request(0).await
        };
        tokio::join!(request(12), sibling);
        Ok(())
    });
    let busy = futures::future::join_all((0..20).map(|_| request(12)));
    let (read, _) = tokio::join!(read, busy);

    assert!(read.is_err(), "{read:?}");
}
