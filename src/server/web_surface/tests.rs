use super::*;
use crate::config::PeerFilterMode;
use axum::{
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{Method, Request, StatusCode},
};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

fn app(dashboard_enabled: bool, root: &Path) -> Router {
    app_with_peer_filter(dashboard_enabled, root, PeerFilterMode::default())
}

fn app_with_peer_filter(dashboard_enabled: bool, root: &Path, mode: PeerFilterMode) -> Router {
    let mut config = crate::config::Config::default();
    config.server.auth_token = Some("web-entry-test-token".into());
    config.server.peer_filter = mode;
    config.cluster.runtime_profile = if dashboard_enabled {
        crate::config::RuntimeProfile::Full
    } else {
        crate::config::RuntimeProfile::Runner
    };
    config.data.dir = root.join("data");
    let state = crate::server::routes::AppState {
        config: Arc::new(config),
        pg_pool: None,
        broadcast_tx: crate::eventbus::new_broadcast(),
        batch_buffer: Default::default(),
        health_registry: None,
        cluster_instance_id: None,
    };
    router(state, &root.join("dashboard"), true)
}

fn request(method: Method, path: &str, peer: &str) -> Request<Body> {
    // A fresh address-bar navigation has neither Origin nor Referer.
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "localhost:8791")
        .body(Body::empty())
        .unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(peer.parse::<std::net::SocketAddr>().unwrap()));
    request
}

#[tokio::test]
async fn runner_browser_entry_explains_profile_without_token_or_dashboard_assets() {
    let root = tempfile::tempdir().unwrap();
    let app = app(false, root.path());
    for peer in ["127.0.0.1:50000", "[::1]:50000", "100.101.102.103:50000"] {
        for path in ["/", "/settings?settingsPanel=providers"] {
            let response = app
                .clone()
                .oneshot(request(Method::GET, path, peer))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{peer} {path}");
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            assert!(
                response.headers()[header::CONTENT_TYPE]
                    .to_str()
                    .unwrap()
                    .starts_with("text/html")
            );
            let body =
                String::from_utf8(to_bytes(response.into_body(), 8192).await.unwrap().to_vec())
                    .unwrap();
            assert!(body.contains("AgentDesk Runner"));
            assert!(body.contains("Hub 장비의 주소"));
            assert!(!body.contains("web-entry-test-token"));
            assert!(!body.contains("Bearer token required"));
        }
    }
    assert!(!root.path().join("dashboard").exists());
    let head = app
        .oneshot(request(Method::HEAD, "/", "127.0.0.1:50000"))
        .await
        .unwrap();
    assert_eq!(head.status(), StatusCode::OK);
    assert!(to_bytes(head.into_body(), 8192).await.unwrap().is_empty());
}

#[tokio::test]
async fn runner_entry_keeps_execution_routes_protected_and_absent_routes_not_found() {
    let root = tempfile::tempdir().unwrap();
    let app = app(false, root.path());
    for (method, path, status) in [
        (Method::GET, "/api/health/detail", StatusCode::UNAUTHORIZED),
        (
            Method::POST,
            "/api/sessions/example/force-kill",
            StatusCode::UNAUTHORIZED,
        ),
        (Method::POST, "/tui/send", StatusCode::UNAUTHORIZED),
        (Method::POST, "/hooks/claude/Stop", StatusCode::UNAUTHORIZED),
        (Method::PUT, "/api/settings", StatusCode::NOT_FOUND),
        (
            Method::POST,
            "/api/provider-auth-profiles/codex/login-start",
            StatusCode::NOT_FOUND,
        ),
        (Method::GET, "/missing", StatusCode::NOT_FOUND),
        (Method::GET, "/api/missing", StatusCode::NOT_FOUND),
        (Method::GET, "/ws", StatusCode::NOT_FOUND),
        (Method::POST, "/", StatusCode::METHOD_NOT_ALLOWED),
    ] {
        let response = app
            .clone()
            .oneshot(request(method.clone(), path, "100.101.102.103:50000"))
            .await
            .unwrap();
        assert_eq!(response.status(), status, "{method} {path}");
    }
}

#[tokio::test]
async fn full_profile_keeps_public_spa_entry_and_protected_api() {
    let root = tempfile::tempdir().unwrap();
    let dashboard = root.path().join("dashboard");
    std::fs::create_dir(&dashboard).unwrap();
    std::fs::write(
        dashboard.join("index.html"),
        "<html>dashboard fixture</html>",
    )
    .unwrap();
    let app = app(true, root.path());
    for path in ["/", "/settings?settingsPanel=providers"] {
        let response = app
            .clone()
            .oneshot(request(Method::GET, path, "127.0.0.1:50000"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            to_bytes(response.into_body(), 1024).await.unwrap(),
            "<html>dashboard fixture</html>"
        );
    }
    let response = app
        .oneshot(request(
            Method::GET,
            "/api/health/detail",
            "100.101.102.103:50000",
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn retired_server_campaign_routes_are_not_found_including_with_spa_installed() {
    let root = tempfile::tempdir().unwrap();
    let dashboard = root.path().join("dashboard");
    std::fs::create_dir(&dashboard).unwrap();
    std::fs::write(
        dashboard.join("index.html"),
        "<html>dashboard fixture</html>",
    )
    .unwrap();
    for enabled in [true, false] {
        let app = app(enabled, root.path());
        for (method, path) in [
            (Method::GET, "/api/server-campaigns"),
            (Method::POST, "/api/server-campaigns"),
            (Method::GET, "/api/server-campaigns/example"),
            (Method::PUT, "/api/server-campaigns/example/definition"),
            (Method::POST, "/api/server-campaigns/example/commands"),
            (Method::GET, "/api/server-campaigns/example/events"),
            (Method::GET, "/api/server-campaigns/pipeline/templates"),
            (Method::GET, "/api/human-waits"),
        ] {
            let mut req = request(method, path, "127.0.0.1:50000");
            req.headers_mut().insert(
                header::AUTHORIZATION,
                "Bearer web-entry-test-token".parse().unwrap(),
            );
            assert_eq!(
                app.clone().oneshot(req).await.unwrap().status(),
                StatusCode::NOT_FOUND,
                "{path}"
            );
        }
    }
}

#[tokio::test]
async fn full_profile_static_assets_preserve_cache_contract() {
    use std::io::Read;

    let root = tempfile::tempdir().unwrap();
    let dashboard = root.path().join("dashboard");
    let assets = dashboard.join("assets");
    std::fs::create_dir_all(&assets).unwrap();
    let index = "<html>dashboard fixture</html>";
    std::fs::write(dashboard.join("index.html"), index).unwrap();
    let script = "console.log('dashboard fixture');\n".repeat(128);
    std::fs::write(assets.join("dashboard-C0de_a-1.js"), &script).unwrap();
    std::fs::write(assets.join("dashboard.js"), &script).unwrap();
    let app = app(true, root.path());

    for (encoding, expected) in [("gzip", Some("gzip")), ("identity", None)] {
        let mut req = request(
            Method::GET,
            "/assets/dashboard-C0de_a-1.js",
            "127.0.0.1:50000",
        );
        req.headers_mut()
            .insert(header::ACCEPT_ENCODING, encoding.parse().unwrap());
        let response = app.clone().oneshot(req).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_ENCODING),
            expected.map(header::HeaderValue::from_static).as_ref()
        );
        assert_eq!(response.headers()[header::VARY], "accept-encoding");
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "public, max-age=31536000, immutable"
        );
        let body = to_bytes(response.into_body(), script.len()).await.unwrap();
        if encoding == "gzip" {
            let mut decoded = String::new();
            flate2::read::GzDecoder::new(body.as_ref())
                .read_to_string(&mut decoded)
                .unwrap();
            assert_eq!(decoded, script);
        } else {
            assert_eq!(body, script);
        }
    }

    for path in [
        "/",
        "/index.html",
        "/settings",
        "/assets/missing-BadHash1.js",
    ] {
        let response = app
            .clone()
            .oneshot(request(Method::GET, path, "127.0.0.1:50000"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-cache");
        assert_eq!(to_bytes(response.into_body(), 1024).await.unwrap(), index);
    }

    let response = app
        .oneshot(request(
            Method::GET,
            "/assets/dashboard.js",
            "127.0.0.1:50000",
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(!response.headers().contains_key(header::CACHE_CONTROL));
}

// Protected in every profile, so a peer that passes the filter gets the auth 401.
const PEER_PROBE_PATH: &str = "/api/sessions/example/force-kill";

async fn peer_probe(app: &Router, peer: &str) -> (StatusCode, String) {
    let response = app
        .clone()
        .oneshot(request(Method::POST, PEER_PROBE_PATH, peer))
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 8192).await.unwrap();
    (status, String::from_utf8(body.to_vec()).unwrap())
}

#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogBuffer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuffer {
    type Writer = LogBuffer;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

fn capture_warnings() -> (LogBuffer, tracing::subscriber::DefaultGuard) {
    let buffer = LogBuffer::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .without_time()
        .with_writer(buffer.clone())
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    (buffer, tracing::subscriber::set_default(subscriber))
}

fn peer_filter_warnings(buffer: &LogBuffer) -> Vec<String> {
    String::from_utf8_lossy(&buffer.0.lock().unwrap())
        .lines()
        .filter(|line| line.contains("peer filter:"))
        .map(str::to_string)
        .collect()
}

const TRUSTED_PEERS: [&str; 12] = [
    "127.0.0.1",
    "127.255.0.9",
    "[::1]",
    "[::ffff:127.0.0.1]",
    "100.64.0.0",
    "100.127.255.255",
    "100.64.0.11",
    "[::ffff:100.64.0.1]",
    "[::ffff:100.71.1.1]",
    "[fd7a:115c:a1e0::]",
    "[fd7a:115c:a1e0::1]",
    "[fd7a:115c:a1e0:ffff:ffff:ffff:ffff:ffff]",
];

const PRIVATE_LAN_PEERS: [&str; 15] = [
    "10.0.0.5",
    "10.1.0.4",
    "172.16.0.1",
    "172.31.255.255",
    "192.168.1.10",
    "169.254.1.1",
    "[fc00::1]",
    "[fd00::1]",
    "[fdff::1]",
    "[fd7a:115c:a1e1::1]",
    "[fd7a:115c:a1df:ffff::1]",
    "[fe80::1]",
    "[::ffff:192.168.1.10]",
    "[::ffff:10.0.0.5]",
    "[::ffff:169.254.1.1]",
];

const PUBLIC_PEERS: [&str; 13] = [
    "192.0.2.2",
    "8.8.8.8",
    "11.0.0.1",
    "100.63.255.255",
    "100.128.0.0",
    "172.15.255.255",
    "172.32.0.1",
    "[2001:db8::1]",
    "[2606:4700::1111]",
    "[fec0::1]",
    "[::ffff:8.8.8.8]",
    // IPv4-compatible, not mapped: stays IPv6, so it must not pass as loopback or Tailscale.
    "[::127.0.0.1]",
    "[::100.71.1.1]",
];

#[tokio::test]
async fn tailnet_only_rejects_private_lan_and_public_peers() {
    let root = tempfile::tempdir().unwrap();
    // The default is what an install gets without configuring the filter.
    let app = app_with_peer_filter(false, root.path(), PeerFilterMode::default());
    let (buffer, _guard) = capture_warnings();
    for peer in TRUSTED_PEERS {
        let (status, body) = peer_probe(&app, &format!("{peer}:50000")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{peer} must reach auth");
        assert!(!body.contains("peer_not_allowed"), "{peer}: {body}");
    }
    let refused: Vec<&str> = PRIVATE_LAN_PEERS.into_iter().chain(PUBLIC_PEERS).collect();
    for peer in &refused {
        let (status, body) = peer_probe(&app, &format!("{peer}:50000")).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{peer} must be rejected");
        assert!(body.contains("peer_not_allowed"), "{peer}: {body}");
    }
    let warnings = peer_filter_warnings(&buffer);
    assert_eq!(warnings.len(), refused.len(), "{warnings:#?}");
    for (line, peer) in warnings.iter().zip(&refused) {
        // Compare in display form: `::127.0.0.1` is logged as `::7f00:1`.
        let ip: std::net::IpAddr = peer.trim_matches(['[', ']']).parse().unwrap();
        assert!(line.contains(&format!("peer_ip={ip} ")), "{line}");
        assert!(line.contains("peer_class=outside"), "{line}");
        assert!(line.contains("tailnet_only"), "{line}");
    }
}

#[tokio::test]
async fn loopback_and_tailscale_peers_are_never_warned() {
    let root = tempfile::tempdir().unwrap();
    for mode in [PeerFilterMode::Log, PeerFilterMode::TailnetOnly] {
        let app = app_with_peer_filter(false, root.path(), mode);
        let (buffer, _guard) = capture_warnings();
        for peer in TRUSTED_PEERS {
            let (status, _) = peer_probe(&app, &format!("{peer}:50000")).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{mode:?} {peer}");
        }
        let warnings = peer_filter_warnings(&buffer);
        assert!(warnings.is_empty(), "{mode:?} {warnings:#?}");
    }
}

#[tokio::test]
async fn log_mode_serves_outside_peers_unchanged_and_warns_once_per_peer() {
    let root = tempfile::tempdir().unwrap();
    let off = app_with_peer_filter(false, root.path(), PeerFilterMode::Off);
    let log = app_with_peer_filter(false, root.path(), PeerFilterMode::Log);
    let unfiltered = peer_probe(&off, "8.8.8.8:50000").await;
    assert_eq!(unfiltered.0, StatusCode::UNAUTHORIZED);

    let (buffer, _guard) = capture_warnings();
    let peers: Vec<String> = ["8.8.8.8:50000", "8.8.8.8:50001", "[2606:4700::1111]:50000"]
        .into_iter()
        .map(str::to_string)
        .chain(PRIVATE_LAN_PEERS.map(|peer| format!("{peer}:50000")))
        .collect();
    for peer in &peers {
        assert_eq!(peer_probe(&log, peer).await, unfiltered, "{peer}");
    }
    let warnings = peer_filter_warnings(&buffer);
    let warned_ips: Vec<&str> = ["8.8.8.8", "2606:4700::1111"]
        .into_iter()
        .chain(PRIVATE_LAN_PEERS.map(|peer| peer.trim_start_matches('[').trim_end_matches(']')))
        .collect();
    assert_eq!(warnings.len(), warned_ips.len(), "{warnings:#?}");
    for (line, ip) in warnings.iter().zip(warned_ips) {
        assert!(line.contains(&format!("peer_ip={ip} ")), "{line}");
        assert!(line.contains("peer_class=outside"), "{line}");
        assert!(line.contains("WARN"), "{line}");
    }
}

#[tokio::test]
async fn off_mode_keeps_unfiltered_behavior_without_warnings() {
    let root = tempfile::tempdir().unwrap();
    let app = app_with_peer_filter(false, root.path(), PeerFilterMode::Off);
    let (buffer, _guard) = capture_warnings();
    let (status, body) = peer_probe(&app, "8.8.8.8:50000").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(!body.contains("peer_not_allowed"), "{body}");
    assert!(peer_filter_warnings(&buffer).is_empty());
}

#[tokio::test]
async fn tailnet_only_covers_dashboard_static_entry_and_websocket_route() {
    let root = tempfile::tempdir().unwrap();
    let dashboard = root.path().join("dashboard");
    std::fs::create_dir(&dashboard).unwrap();
    std::fs::write(dashboard.join("index.html"), "<html>dashboard</html>").unwrap();
    let app = app_with_peer_filter(true, root.path(), PeerFilterMode::TailnetOnly);
    for peer in ["8.8.8.8:50000", "192.168.1.10:50000"] {
        for path in ["/", "/ws", "/missing"] {
            let response = app
                .clone()
                .oneshot(request(Method::GET, path, peer))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{peer} {path}");
        }
    }
    let response = app
        .oneshot(request(Method::GET, "/", "100.101.102.103:50000"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[path = "browser_guard_tests.rs"]
mod browser_guard_tests;

#[tokio::test]
async fn conditional_routine_hook_rejection_warnings_redact_the_token() {
    use crate::test_support::wait::{WAIT_CAP, await_within};

    let root = tempfile::tempdir().unwrap();
    let app = app(true, root.path());
    let (buffer, _guard) = capture_warnings();
    let token = "fixture-webhook-token-must-not-appear";
    let path = format!("/api/routines/example/hook/{token}");
    let outside = request(Method::POST, &path, "192.0.2.9:50000");
    let mut wrong_host = request(Method::POST, &path, "100.64.0.9:50000");
    wrong_host
        .headers_mut()
        .insert("host", "foreign.invalid".parse().unwrap());
    for request in [outside, wrong_host] {
        let response = await_within(app.clone().oneshot(request), WAIT_CAP)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    let logs = buffer.0.lock().unwrap();
    let logs = String::from_utf8_lossy(&logs);
    assert_eq!(
        logs.matches("/api/routines/{id}/hook/***").count(),
        2,
        "{logs}"
    );
    assert!(!logs.contains(token));
}
