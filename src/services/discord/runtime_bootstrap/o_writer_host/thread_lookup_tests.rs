use super::*;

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
        &[],
    )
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
