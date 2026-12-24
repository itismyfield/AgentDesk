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
        UiFeatureFlags {
            two_message_panel_enabled: false,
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

#[tokio::test]
async fn i10742_many_thread_boot_stays_under_one_discord_request_cap() {
    use crate::services::discord::shared_state::test_rest;
    use crate::services::tui_o::writer::DiscordPort;
    use axum::response::IntoResponse;

    const THREADS: u64 = 60;
    let load = Arc::new(std::sync::Mutex::new(RestLoad::default()));
    let seen = Arc::clone(&load);
    let app = axum::Router::new().fallback(axum::routing::any(move |uri: axum::http::Uri| {
        let load = Arc::clone(&seen);
        async move {
            let identity = uri.path().ends_with("/users/@me");
            {
                let mut load = load.lock().unwrap();
                load.in_flight += 1;
                load.peak = load.peak.max(load.in_flight);
                load.identity += usize::from(identity);
                load.arrivals.push(std::time::Instant::now());
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
            load.lock().unwrap().in_flight -= 1;
            if identity {
                axum::Json(serde_json::json!({"id": "10742", "username": "owner",
                    "discriminator": "0001", "avatar": null, "bot": true}))
                .into_response()
            } else if uri.path().ends_with("/messages") {
                axum::Json(serde_json::json!([])).into_response()
            } else {
                axum::http::StatusCode::NOT_FOUND.into_response()
            }
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = Arc::new(
        serenity::HttpBuilder::new("i10742-boot-cap")
            .proxy(origin)
            .ratelimiter_disabled(true)
            .build(),
    );
    let _rest = test_rest::install(Arc::clone(&http));
    let shared = shared();

    let boots = (1..=THREADS).map(|thread| {
        let port = GatewayPort::new(Arc::clone(&http), 10742);
        let shared = Arc::clone(&shared);
        async move {
            assert!(prepare_owner_rest(&shared).await);
            assert!(port.history_after(thread, 1).await.unwrap().is_empty());
            assert!(port.message(thread, 1).await.unwrap().is_none());
        }
    });
    futures::future::join_all(boots).await;
    server.abort();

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
