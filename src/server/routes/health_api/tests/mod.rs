use super::{
    RegistryPurgeDecision, discord_send_caller_class, public_health_json, registry_purge_decision,
};
use crate::test_support::wait::{WAIT_CAP, join_within};
use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, Request, StatusCode, header::AUTHORIZATION},
};
use serde_json::json;
use std::{path::Path, sync::Arc, sync::MutexGuard};
use tower::ServiceExt;

fn empty_headers() -> HeaderMap {
    HeaderMap::new()
}

fn source_headers(source: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("x-agentdesk-source", source.parse().expect("valid source"));
    headers
}

#[test]
fn discord_send_caller_class_uses_header_when_present() {
    use crate::services::message_outbox::source_registry::SendCallerClass;

    let loopback = "127.0.0.1:8791".parse().unwrap();
    let remote = "10.0.0.5:8791".parse().unwrap();

    assert_eq!(
        discord_send_caller_class(loopback, &source_headers("cli")),
        SendCallerClass::Cli
    );
    assert_eq!(
        discord_send_caller_class(loopback, &source_headers("dashboard")),
        SendCallerClass::Dashboard
    );
    assert_eq!(
        discord_send_caller_class(loopback, &source_headers("not-a-caller-class")),
        SendCallerClass::Unknown
    );
    assert_eq!(
        discord_send_caller_class(remote, &source_headers("internal")),
        SendCallerClass::Unknown
    );
}

#[test]
fn discord_send_caller_class_keeps_headerless_loopback_compatibility() {
    use crate::services::message_outbox::source_registry::SendCallerClass;

    assert_eq!(
        discord_send_caller_class("127.0.0.1:8791".parse().unwrap(), &empty_headers()),
        SendCallerClass::LoopbackInternal
    );
    for headers in [empty_headers(), source_headers("internal")] {
        for (peer, expected) in [
            ("[::ffff:127.0.0.1]:8791", SendCallerClass::LoopbackInternal),
            ("[::ffff:192.0.2.1]:8791", SendCallerClass::Unknown),
            ("[::127.0.0.1]:8791", SendCallerClass::Unknown),
        ] {
            assert_eq!(
                discord_send_caller_class(peer.parse().unwrap(), &headers),
                expected
            );
        }
    }
    assert_eq!(
        discord_send_caller_class("10.0.0.5:8791".parse().unwrap(), &empty_headers()),
        SendCallerClass::Unknown
    );
}

fn test_api_router_with_config(config: crate::config::Config) -> axum::Router {
    test_api_router_with_config_and_registry(config, None)
}

pub(super) fn test_api_router_with_config_and_registry(
    config: crate::config::Config,
    health_registry: Option<Arc<crate::services::discord::health::HealthRegistry>>,
) -> axum::Router {
    let mut engine_config = crate::config::Config::default();
    engine_config.policies.hot_reload = false;
    let engine = crate::ke_engine_test_host::policy_engine(&engine_config).unwrap();
    let tx = crate::eventbus::new_broadcast();
    let buf = crate::eventbus::spawn_batch_flusher(tx.clone());
    crate::server::routes::api_router_with_pg(engine, config, tx, buf, health_registry, None)
}

fn control_request(peer: &str) -> Request<Body> {
    control_request_for("/discord/send", peer, r#"{"content":"hello"}"#)
}

fn reload_bot_tokens_request(peer: &str) -> Request<Body> {
    control_request_for("/discord/bot-tokens/reload", peer, "")
}

fn control_request_for(uri: &str, peer: &str, body: &str) -> Request<Body> {
    let mut request = Request::builder()
        .method("POST")
        .uri(uri)
        .body(Body::from(body.to_string()))
        .unwrap();
    request.extensions_mut().insert(axum::extract::ConnectInfo(
        peer.parse::<std::net::SocketAddr>().unwrap(),
    ));
    request
}

pub(super) struct EnvVarGuard {
    key: String,
    previous_value: Option<std::ffi::OsString>,
    _lock: MutexGuard<'static, ()>,
}

impl EnvVarGuard {
    pub(super) fn set_path(key: &str, path: &Path) -> Self {
        let lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let previous_value = std::env::var_os(key);
        unsafe { std::env::set_var(key, path) };
        Self {
            key: key.to_string(),
            previous_value,
            _lock: lock,
        }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        match &self.previous_value {
            Some(value) => unsafe { std::env::set_var(&self.key, value) },
            None => unsafe { std::env::remove_var(&self.key) },
        }
    }
}

fn write_test_bot_token(root: &Path, bot_name: &str, token: &str) {
    crate::runtime_layout::ensure_credential_layout(root).unwrap();
    let path = crate::runtime_layout::credential_token_path(root, bot_name);
    crate::utils::secret_file::write_secret_file(&path, format!("{token}\n"))
        .expect("write test bot token");
}

#[tokio::test]
async fn discord_control_router_rejects_non_loopback_auth_token_without_bearer() {
    let mut config = crate::config::Config::default();
    config.server.host = "0.0.0.0".to_string();
    config.server.auth_token = Some("secret".to_string());
    let app = test_api_router_with_config(config);

    let response = app.oneshot(control_request("10.0.0.5:8791")).await.unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn discord_control_router_rejects_same_origin_bypass_without_bearer() {
    // The auth middleware honours `Origin: localhost` only from a loopback peer, so a
    // forged same-origin header from the LAN is rejected with 401.
    let mut config = crate::config::Config::default();
    config.server.host = "0.0.0.0".to_string();
    config.server.auth_token = Some("secret".to_string());
    let app = test_api_router_with_config(config);

    let mut request = control_request("10.0.0.5:8791");
    request.headers_mut().insert(
        "origin",
        "http://localhost:8791".parse().expect("valid origin"),
    );
    let response = app.oneshot(request).await.unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn discord_control_router_allows_non_loopback_with_bearer() {
    let mut config = crate::config::Config::default();
    config.server.host = "0.0.0.0".to_string();
    config.server.auth_token = Some("secret".to_string());
    let app = test_api_router_with_config(config);

    let mut request = control_request("10.0.0.5:8791");
    request
        .headers_mut()
        .insert(AUTHORIZATION, "Bearer secret".parse().unwrap());
    let response = app.oneshot(request).await.unwrap();

    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn discord_control_router_keeps_loopback_dev_flow_without_auth_token() {
    let mut config = crate::config::Config::default();
    config.server.host = "0.0.0.0".to_string();
    let app = test_api_router_with_config(config);

    let response = app
        .oneshot(control_request("127.0.0.1:8791"))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn discord_send_router_applies_explicit_cli_source_gate_on_loopback() {
    let mut config = crate::config::Config::default();
    config.server.host = "0.0.0.0".to_string();
    let registry = Arc::new(crate::services::discord::health::HealthRegistry::new());
    let app = test_api_router_with_config_and_registry(config, Some(registry));

    let mut request = control_request_for(
        "/discord/send",
        "127.0.0.1:8791",
        r#"{"target":"channel:999999999999999999","content":"hello","source":"system"}"#,
    );
    request
        .headers_mut()
        .insert("x-agentdesk-source", "cli".parse().unwrap());

    let response = app.oneshot(request).await.unwrap();

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["ok"], false);
    assert_eq!(body["error"], "source not allowed for this caller");
}

#[tokio::test]
async fn discord_control_router_rejects_non_loopback_without_auth_token() {
    let mut config = crate::config::Config::default();
    config.server.host = "0.0.0.0".to_string();
    let app = test_api_router_with_config(config);

    let response = app.oneshot(control_request("10.0.0.5:8791")).await.unwrap();

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn discord_bot_token_reload_router_rejects_non_loopback_auth_token_without_bearer() {
    let mut config = crate::config::Config::default();
    config.server.host = "0.0.0.0".to_string();
    config.server.auth_token = Some("secret".to_string());
    let app = test_api_router_with_config(config);

    let response = app
        .oneshot(reload_bot_tokens_request("10.0.0.5:8791"))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn discord_bot_token_reload_router_rejects_non_loopback_without_auth_token() {
    let mut config = crate::config::Config::default();
    config.server.host = "0.0.0.0".to_string();
    let app = test_api_router_with_config(config);

    let response = app
        .oneshot(reload_bot_tokens_request("10.0.0.5:8791"))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[test]
fn discord_bot_token_reload_router_reports_success_without_exposing_tokens() {
    let runtime_root = tempfile::tempdir().expect("temp runtime root");
    let _env = EnvVarGuard::set_path("AGENTDESK_ROOT_DIR", runtime_root.path());
    write_test_bot_token(runtime_root.path(), "announce", "announce-token");
    write_test_bot_token(runtime_root.path(), "notify", "notify-token");

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");
    runtime.block_on(async {
        let mut config = crate::config::Config::default();
        config.server.host = "0.0.0.0".to_string();
        let registry = Arc::new(crate::services::discord::health::HealthRegistry::new());
        let app = test_api_router_with_config_and_registry(config, Some(registry));

        let response = app
            .oneshot(reload_bot_tokens_request("127.0.0.1:8791"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();

        assert_eq!(body["ok"], true);
        assert_eq!(body["status"], "reloaded");
        assert_eq!(body["report"]["announce"]["status"], "reloaded");
        assert_eq!(body["report"]["notify"]["status"], "reloaded");
        assert_eq!(
            body["report"]["scopes"]["utility_rest_clients"]["status"],
            "reload_supported"
        );
        assert_eq!(
            body["report"]["scopes"]["utility_rest_clients"]["restart_required"],
            false
        );
        assert_eq!(
            body["report"]["scopes"]["provider_runtime_cached_token"]["status"],
            "restart_required"
        );
        assert_eq!(
            body["report"]["scopes"]["provider_runtime_cached_token"]["restart_required"],
            true
        );
        assert_eq!(
            body["report"]["scopes"]["provider_gateway_session"]["status"],
            "restart_required"
        );
        assert_eq!(
            body["report"]["scopes"]["provider_gateway_session"]["restart_required"],
            true
        );
        assert_eq!(
            body["report"]["provider_cached_bot_token_scope"],
            "announce/notify HealthRegistry clients are reloaded; provider runtime SharedData.cached_bot_token is restart-only"
        );
        assert!(!String::from_utf8_lossy(&bytes).contains("announce-token"));
        assert!(!String::from_utf8_lossy(&bytes).contains("notify-token"));
    });
}

#[test]
fn discord_bot_token_reload_router_reports_missing_or_invalid_credentials() {
    let runtime_root = tempfile::tempdir().expect("temp runtime root");
    let _env = EnvVarGuard::set_path("AGENTDESK_ROOT_DIR", runtime_root.path());
    crate::runtime_layout::ensure_credential_layout(runtime_root.path()).unwrap();
    let notify_path = crate::runtime_layout::credential_token_path(runtime_root.path(), "notify");
    crate::utils::secret_file::write_secret_file(&notify_path, "   \n")
        .expect("write invalid notify token");

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");
    runtime.block_on(async {
        let mut config = crate::config::Config::default();
        config.server.host = "0.0.0.0".to_string();
        let registry = Arc::new(crate::services::discord::health::HealthRegistry::new());
        let app = test_api_router_with_config_and_registry(config, Some(registry));

        let response = app
            .oneshot(reload_bot_tokens_request("127.0.0.1:8791"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();

        assert_eq!(body["ok"], false);
        assert_eq!(body["status"], "no_valid_credentials_loaded");
        assert_eq!(body["report"]["announce"]["status"], "missing_or_invalid");
        assert_eq!(body["report"]["announce"]["previous_client_kept"], false);
        assert_eq!(body["report"]["notify"]["status"], "missing_or_invalid");
        assert_eq!(body["report"]["notify"]["previous_client_kept"], false);
        assert_eq!(
            body["report"]["scopes"]["provider_runtime_cached_token"]["restart_required"],
            true
        );
        let response_text = String::from_utf8_lossy(&bytes);
        assert!(!response_text.contains("announce-token"));
        assert!(!response_text.contains("notify-token"));
    });
}

#[tokio::test]
async fn health_detail_reports_provider_runtime_bot_token_restart_required() {
    let mut config = crate::config::Config::default();
    config.server.host = "0.0.0.0".to_string();
    let registry = Arc::new(crate::services::discord::health::HealthRegistry::new());
    let app = test_api_router_with_config_and_registry(config, Some(registry));

    let mut request = Request::builder()
        .method("GET")
        .uri("/health/detail")
        .body(Body::empty())
        .unwrap();
    request.extensions_mut().insert(axum::extract::ConnectInfo(
        "127.0.0.1:8791".parse::<std::net::SocketAddr>().unwrap(),
    ));
    let response = app.oneshot(request).await.unwrap();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();

    assert_eq!(
        body["bot_token_reload_scopes"]["provider_runtime_cached_token"]["status"],
        "restart_required"
    );
    assert_eq!(
        body["bot_token_reload_scopes"]["provider_runtime_cached_token"]["restart_required"],
        true
    );
    assert_eq!(
        body["bot_token_reload_scopes"]["provider_gateway_session"]["restart_required"],
        true
    );
}

#[test]
fn public_health_json_redacts_provider_and_mailbox_details() {
    let public = public_health_json(json!({
        "status": "degraded",
        "version": "0.1.2",
        "db": true,
        "dashboard": false,
        "providers": [{"name": "codex", "connected": true}],
        "mailboxes": [{"channel_id": 123, "has_cancel_token": true}],
        "config_audit": {"warnings": ["secret-ish path"]},
        "degraded_reasons": ["provider:codex:pending_queue_depth:2"],
    }));

    assert_eq!(public["status"], "degraded");
    assert_eq!(public["version"], "0.1.2");
    assert_eq!(public["db"], true);
    assert_eq!(public["dashboard"], false);
    assert_eq!(public["degraded"], true);
    assert!(public.get("providers").is_none());
    assert!(public.get("mailboxes").is_none());
    assert!(public.get("config_audit").is_none());
    // Known-provider reasons are carried verbatim.
    assert_eq!(
        public["degraded_reasons"],
        json!(["provider:codex:pending_queue_depth:2"])
    );
}

#[test]
fn public_health_json_degraded_iff_reasons_nonempty() {
    // degraded => reasons present AND non-empty.
    let degraded = public_health_json(json!({
        "status": "degraded",
        "version": "0.1.2",
        "db": false,
        "dashboard": true,
        "server_up": true,
        "degraded_reasons": ["db_unavailable", "provider:claude:pending_queue_depth:1"],
    }));
    assert_eq!(degraded["degraded"], json!(true));
    let degraded_reasons = degraded["degraded_reasons"]
        .as_array()
        .expect("degraded_reasons is an array on public health");
    assert!(
        !degraded_reasons.is_empty(),
        "degraded health must carry non-empty degraded_reasons"
    );
    assert_eq!(
        degraded["degraded_reasons"],
        json!(["db_unavailable", "provider:claude:pending_queue_depth:1"])
    );

    // healthy => reasons present but EMPTY, and degraded is false.
    let healthy = public_health_json(json!({
        "status": "healthy",
        "version": "0.1.2",
        "db": true,
        "dashboard": true,
        "server_up": true,
        "degraded_reasons": [],
    }));
    assert_eq!(healthy["degraded"], json!(false));
    assert_eq!(healthy["degraded_reasons"], json!([]));

    // absent upstream array => still present as [].
    let absent = public_health_json(json!({
        "status": "healthy",
        "version": "0.1.2",
        "db": true,
        "dashboard": true,
        "server_up": true,
    }));
    assert_eq!(absent["degraded"], json!(false));
    assert_eq!(absent["degraded_reasons"], json!([]));
}

/// `degraded_reasons` decides `degraded`; `startup_degraded_reasons` does not, so the
/// two must stay distinct public fields.
#[test]
fn public_health_json_keeps_degraded_and_startup_reasons_distinct() {
    let public = public_health_json(json!({
        "status": "degraded",
        "version": "0.1.2",
        "db": true,
        "dashboard": true,
        "server_up": true,
        "degraded_reasons": ["provider:codex:disconnected"],
        "startup_degraded": true,
        "startup_degraded_reasons": ["startup_doctor:disk_check:warned"],
    }));
    assert_eq!(public["degraded"], json!(true));
    assert_eq!(
        public["degraded_reasons"],
        json!(["provider:codex:disconnected"])
    );
    assert_eq!(
        public["startup_degraded_reasons"],
        json!(["startup_doctor:disk_check:warned"])
    );
    assert_ne!(
        public["degraded_reasons"],
        public["startup_degraded_reasons"]
    );
}

/// No part of an operator-chosen provider id, colons included, may reach the public
/// body; known providers pass through verbatim.
#[test]
fn public_health_json_sanitizes_provider_ids_including_colons() {
    // (raw provider name, reason suffix, sensitive tokens that must NOT
    //  appear anywhere in public, expected sanitized public element).
    let cases: &[(&str, &str, &[&str], &str)] = &[
        // simple unknown id
        (
            "prod-mini-01",
            "disconnected",
            &["prod-mini-01"],
            "provider:unsupported:disconnected",
        ),
        // 1. colon IN the name — the tail (`customerA`) must not survive
        (
            "prod-mini-01:customerA",
            "disconnected",
            &["prod-mini-01", "customerA"],
            "provider:unsupported:disconnected",
        ),
        // 2. many colons
        (
            "a:b:c",
            "restart_pending",
            &["a:b:c"],
            "provider:unsupported:restart_pending",
        ),
        // 3. empty name
        (
            "",
            "reconcile_in_progress",
            &[],
            "provider:unsupported:reconcile_in_progress",
        ),
        // 4. unicode + control chars in the name
        (
            "기밀-🤖\u{7}\u{202e}HOSTSECRET",
            "disconnected",
            &["기밀", "🤖", "HOSTSECRET"],
            "provider:unsupported:disconnected",
        ),
        // colon-in-name with a COUNTED reason — only the digit count survives
        (
            "evil:host",
            "pending_queue_depth:7",
            &["evil", "host"],
            "provider:unsupported:pending_queue_depth:7",
        ),
        // left-anchor bypass attempt: a real id used as a name prefix
        (
            "codex:leak",
            "disconnected",
            &["leak"],
            "provider:unsupported:disconnected",
        ),
        // unknown reason keyword -> fail closed, name AND reason dropped
        (
            "secret-host",
            "totally_new_reason",
            &["secret-host", "totally_new_reason"],
            "provider:unsupported",
        ),
    ];

    for (name, reason, sensitive, expected) in cases {
        let raw = format!("provider:{name}:{reason}");
        let full = json!({
            "status": "unhealthy", "version": "0.1.2", "db": true,
            "dashboard": true, "server_up": true,
            "degraded_reasons": [raw.clone()],
        });
        // detail/raw snapshot keeps the value verbatim (authenticated path).
        assert_eq!(
            full["degraded_reasons"],
            json!([raw]),
            "detail/raw must retain verbatim reason for {raw:?}"
        );

        let public = public_health_json(full);
        let text = public.to_string();
        for tok in *sensitive {
            assert!(
                !text.contains(tok),
                "sensitive token {tok:?} leaked for raw {raw:?}: {text}"
            );
        }
        assert_eq!(
            public["degraded_reasons"],
            json!([expected]),
            "wrong sanitized value for raw {raw:?}"
        );
        assert_eq!(public["degraded"], json!(true));
    }

    // 5. supported providers are FULLY preserved (including numeric tails)
    // even when mixed with a sanitized unknown id and a non-provider reason.
    let mixed = public_health_json(json!({
        "status": "unhealthy", "version": "0.1.2", "db": false,
        "dashboard": true, "server_up": true,
        "degraded_reasons": [
            "provider:codex:pending_queue_depth:2",
            "provider:claude:disconnected",
            "provider:antigravity:recovering_channels:4",
            "provider:qwen:recovering_channels:5",
            "provider:prod-mini-01:customerA:disconnected",
            "db_unavailable"
        ],
    }));
    assert_eq!(
        mixed["degraded_reasons"],
        json!([
            "provider:codex:pending_queue_depth:2",
            "provider:claude:disconnected",
            "provider:antigravity:recovering_channels:4",
            "provider:unsupported:recovering_channels:5",
            "provider:unsupported:disconnected",
            "db_unavailable"
        ])
    );
    let mixed_text = mixed.to_string();
    assert!(!mixed_text.contains("prod-mini-01"));
    assert!(!mixed_text.contains("customerA"));
}

#[test]
fn public_health_preserves_native_boot_refused_without_detail() {
    let detail = "cold_source_boundary_unreadable:/private/transcript.jsonl:Permission_denied";
    let public = public_health_json(json!({
        "status": "degraded",
        "degraded_reasons": [
            format!("provider:claude:native_boot_refused:{detail}"),
            format!("provider:claude:private-host:native_boot_refused:{detail}"),
            format!("provider:claude:native_boot_refused_extra:{detail}"),
            "provider:claude:native_boot_refused",
            "provider:claude:native_boot_refused:",
        ],
    }));
    assert_eq!(
        public["degraded_reasons"],
        json!([
            "provider:claude:native_boot_refused",
            "provider:unsupported",
            "provider:unsupported",
            "provider:unsupported",
            "provider:unsupported",
        ])
    );
    assert!(!public.to_string().contains("/private/transcript.jsonl"));
}

/// Operators need these keywords publicly to tell a standby node from a wedged reconcile.
#[test]
fn public_health_json_preserves_standby_and_stalled_reconcile_reasons() {
    let public = public_health_json(json!({
        "status": "degraded", "version": "0.1.2", "db": true,
        "dashboard": true, "server_up": true,
        "degraded_reasons": [
            "provider:codex:gateway_standby",
            "provider:codex:reconcile_stalled",
            "provider:prod-mini-01:reconcile_stalled",
            "gateway_standby",
        ],
    }));

    assert_eq!(
        public["degraded_reasons"],
        json!([
            "provider:codex:gateway_standby",
            "provider:codex:reconcile_stalled",
            // Unknown provider id is still replaced wholesale.
            "provider:unsupported:reconcile_stalled",
            // Cluster-level reason: no `provider:` prefix, passed through.
            "gateway_standby",
        ])
    );
    assert!(!public.to_string().contains("prod-mini-01"));
}

/// Pins the `public_health_json` hop, which snapshot-level tests cannot see; the
/// reasons are the exact shape the relay polarity pass emits.
#[test]
fn public_health_json_carries_the_relay_verdict_axis_onto_the_summary() {
    let detail = json!({
        "status": "degraded",
        "version": "0.1.2",
        "db": true,
        "dashboard": true,
        "server_up": true,
        "fully_recovered": true,
        "degraded_reasons": [
            "relay_verdict_unknown_codex_100000000000000051",
            "relay_verdict_degraded_claude_100000000000000053",
        ],
    });
    let public = public_health_json(detail.clone());
    assert_eq!(
        public["status"], detail["status"],
        "the summary must report the status the detail build computed"
    );
    assert_eq!(
        public["degraded_reasons"], detail["degraded_reasons"],
        "the relay-verdict reasons must reach the unauthenticated body intact"
    );
    assert_eq!(public["ok"], json!(false));
    assert_eq!(public["degraded"], json!(true));
}

/// Pins the allowlist hop for `expired_relay_ledgers`, which snapshot-level tests
/// cannot see.
#[test]
fn public_health_json_carries_the_expired_relay_ledgers_onto_the_summary() {
    let detail = json!({
        "status": "degraded",
        "version": "0.1.2",
        "db": true,
        "dashboard": true,
        "server_up": true,
        "fully_recovered": true,
        "degraded_reasons": ["relay_verdict_unknown_codex_100000000000000051"],
        "expired_relay_ledgers": [
            "relay_verdict_expired_claude_100000000000000053",
            "relay_verdict_expired_codex_1479671299000000000",
        ],
    });
    let public = public_health_json(detail.clone());
    assert_eq!(
        public["expired_relay_ledgers"], detail["expired_relay_ledgers"],
        "the expired-ledger vector must reach the unauthenticated body intact"
    );
    assert_eq!(
        public["degraded_reasons"], detail["degraded_reasons"],
        "an expiry must not be laundered into the degraded axis on the way out"
    );
}

#[test]
fn public_expired_relay_ledgers_never_move_ok_and_default_to_an_empty_vector() {
    let expired_only = public_health_json(json!({
        "status": "healthy",
        "version": "0.1.2",
        "db": true,
        "dashboard": true,
        "server_up": true,
        "fully_recovered": true,
        "degraded_reasons": [],
        "expired_relay_ledgers": ["relay_verdict_expired_codex_100000000000000051"],
    }));
    assert_eq!(expired_only["ok"], json!(true));
    assert_eq!(expired_only["degraded"], json!(false));
    let ledger_matches_fixture = expired_only["expired_relay_ledgers"]
        == json!(["relay_verdict_expired_codex_100000000000000051"]);
    assert!(ledger_matches_fixture, "expired-ledger fixture mismatch");

    let absent = public_health_json(json!({
        "status": "healthy",
        "version": "0.1.2",
        "db": true,
        "dashboard": true,
        "server_up": true,
    }));
    assert_eq!(
        absent["expired_relay_ledgers"],
        json!([]),
        "the key is always present so a counting reader never has to branch on absence"
    );
}

/// Both URLs off one registry; the relay axis itself is covered in `health::snapshot`,
/// which can reach registry internals.
#[test]
fn summary_and_detail_routes_agree_on_status_and_degraded_reasons() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");
    let registry = Some(Arc::new(
        crate::services::discord::health::HealthRegistry::new(),
    ));

    let public = runtime.block_on(health_body("/health", registry.clone()));
    let detail = runtime.block_on(health_body("/health/detail", registry));

    assert_eq!(
        public["status"], detail["status"],
        "the summary route must not report a healthier status than the detail route"
    );
    assert_eq!(
        public["degraded_reasons"], detail["degraded_reasons"],
        "the summary route must carry the detail route's degraded reasons"
    );
    assert!(
        !detail["degraded_reasons"]
            .as_array()
            .expect("detail degraded_reasons is an array")
            .is_empty(),
        "the fixture must produce at least one reason, or the equality above is vacuous"
    );
    assert_eq!(public["ok"], json!(public["status"] == json!("healthy")));
}

#[test]
fn public_health_json_preserves_intake_routing_state() {
    let public = public_health_json(json!({
        "status": "healthy",
        "version": "0.1.2",
        "db": true,
        "dashboard": true,
        "server_up": true,
        "intake_routing": {
            "enabled": true,
            "mode": "observe",
            "source": "yaml",
            "owner_authority_allowlist_size": 2,
            "recent_decision_count": 17,
            "yaml": {
                "enabled": true,
                "mode": "observe",
                "owner_authority_allowlist_size": 2,
                "forward_pre_claim_timeout_secs": 12,
                "stale_claim_recovery_secs": 60
            },
            "env_override": null,
            "warning_count": 0,
            "configuration_warnings": []
        }
    }));
    assert_eq!(public["intake_routing"]["enabled"], json!(true));
    assert_eq!(public["intake_routing"]["mode"], json!("observe"));
    assert_eq!(public["intake_routing"]["source"], json!("yaml"));
    assert_eq!(
        public["intake_routing"]["owner_authority_allowlist_size"],
        json!(2)
    );
    assert_eq!(public["intake_routing"]["recent_decision_count"], json!(17));
    assert_eq!(public["intake_routing"]["warning_count"], json!(0));
    assert_eq!(public["ok"], json!(true));
}

/// Build a `/health` or `/health/detail` request from a loopback peer.
fn health_get(uri: &str) -> Request<Body> {
    let mut request = Request::builder()
        .method("GET")
        .uri(uri)
        .body(Body::empty())
        .expect("valid health request");
    request.extensions_mut().insert(axum::extract::ConnectInfo(
        "127.0.0.1:8791"
            .parse::<std::net::SocketAddr>()
            .expect("loopback peer"),
    ));
    request
}

/// Serve one health request on a fresh router and return the decoded body.
/// `Some(registry)` runs the registry arm of `health_response`, `None` the standalone arm.
pub(super) async fn health_body(
    uri: &str,
    registry: Option<Arc<crate::services::discord::health::HealthRegistry>>,
) -> serde_json::Value {
    let mut config = crate::config::Config::default();
    config.server.host = "0.0.0.0".to_string();
    let app = test_api_router_with_config_and_registry(config, registry);
    let response = app.oneshot(health_get(uri)).await.expect("health response");
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("health body");
    serde_json::from_slice(&bytes).expect("health body is JSON")
}

#[test]
fn public_health_reads_release_source_manifest_from_runtime_root() {
    let runtime_root = tempfile::tempdir().expect("temp runtime root");
    let _env = EnvVarGuard::set_path("AGENTDESK_ROOT_DIR", runtime_root.path());
    let runtime_dir = runtime_root.path().join("runtime");
    std::fs::create_dir_all(&runtime_dir).expect("create runtime directory");
    std::fs::write(
        runtime_dir.join("release-source.json"),
        r#"{"generated_at":"2026-08-12T00:00:00Z","repo_head":"0123456789abcdef0123456789abcdef01234567","latest_postgres_migration":"0104_example.sql","repo_dirty":"false"}"#,
    )
    .expect("write release source manifest");

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");
    for registry in [
        None,
        Some(Arc::new(
            crate::services::discord::health::HealthRegistry::new(),
        )),
    ] {
        let body = runtime.block_on(health_body("/health", registry));
        assert_eq!(body["release_source"]["observation_status"], "observed");
        assert_eq!(
            body["release_source"]["generated_at"],
            "2026-08-12T00:00:00Z"
        );
        assert_eq!(
            body["release_source"]["deployed_repo_head"],
            "0123456789abcdef0123456789abcdef01234567"
        );
        assert_eq!(
            body["release_source"]["deployed_latest_postgres_migration"],
            "0104_example.sql"
        );
        // The checkout-cleanliness verdict rides the same public entry as its head.
        assert_eq!(body["release_source"]["deployed_repo_dirty"], "false");
        assert!(body["release_source"].get("node_hostname").is_none());
    }

    let detail = runtime.block_on(health_body("/health/detail", None));
    assert!(detail["release_source"]["node_hostname"].is_string());
}

#[test]
fn public_health_exposes_rollout_flag_source_on_both_assembly_points() {
    // Peer-rollout comparison reads the PUBLIC endpoint, so provenance must survive the
    // allowlist; registry and standalone assembly are separate branches, so check both.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");
    let expected =
        crate::services::discord::outbound::delivery_record_rollout_health_json()["flag_source"]
            .clone();
    assert!(
        expected["shadow"].is_string() && expected["authority"].is_string(),
        "both rollout axes must report a provenance"
    );

    for registry in [
        None,
        Some(Arc::new(
            crate::services::discord::health::HealthRegistry::new(),
        )),
    ] {
        let assembly = if registry.is_some() {
            "registry"
        } else {
            "standalone"
        };
        for path in ["/health", "/health/detail"] {
            let body = runtime.block_on(health_body(path, registry.clone()));
            assert_eq!(
                body["delivery_record_rollout"]["flag_source"], expected,
                "{path} must carry rollout provenance on the {assembly} assembly branch"
            );
            if path == "/health" {
                assert!(
                    body["release_source"].get("node_hostname").is_none(),
                    "{assembly} public health must keep node_hostname detail-only"
                );
            }
        }
    }
}

#[test]
fn public_health_keeps_each_release_source_fact_independent() {
    let runtime_root = tempfile::tempdir().expect("temp runtime root");
    let _env = EnvVarGuard::set_path("AGENTDESK_ROOT_DIR", runtime_root.path());
    let runtime_dir = runtime_root.path().join("runtime");
    std::fs::create_dir_all(&runtime_dir).expect("create runtime directory");
    let manifest = runtime_dir.join("release-source.json");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");

    std::fs::write(
        &manifest,
        r#"{"generated_at":"2026-08-12T00:00:00Z","repo_head":"unknown","latest_postgres_migration":"0104_example.sql","repo_dirty":"true"}"#,
    )
    .expect("write release source manifest");
    let body = runtime.block_on(health_body("/health", None));
    assert_eq!(body["release_source"]["observation_status"], "partial");
    assert_eq!(
        body["release_source"]["observation_failures"],
        serde_json::json!(["repo_head_invalid"])
    );
    // A dirty checkout is still an OBSERVED fact; only the head failed here.
    assert_eq!(body["release_source"]["deployed_repo_dirty"], "true");
    assert_eq!(
        body["release_source"]["generated_at"],
        "2026-08-12T00:00:00Z"
    );
    assert!(body["release_source"].get("deployed_repo_head").is_none());
    assert_eq!(
        body["release_source"]["deployed_latest_postgres_migration"],
        "0104_example.sql"
    );

    std::fs::write(
        &manifest,
        r#"{"repo_head":"0123456789abcdef0123456789abcdef01234567"}"#,
    )
    .expect("write release source manifest");
    let body = runtime.block_on(health_body("/health/detail", None));
    assert_eq!(body["release_source"]["observation_status"], "partial");
    assert_eq!(
        body["release_source"]["observation_failures"],
        serde_json::json!(["latest_postgres_migration_missing", "repo_dirty_missing"])
    );
    assert_eq!(
        body["release_source"]["deployed_repo_head"],
        "0123456789abcdef0123456789abcdef01234567"
    );
    assert!(
        body["release_source"]
            .get("deployed_latest_postgres_migration")
            .is_none()
    );

    std::fs::write(manifest, r#"{}"#).expect("write release source manifest");
    let body = runtime.block_on(health_body("/health", None));
    assert_eq!(body["release_source"]["observation_status"], "unobserved");
    assert_eq!(
        body["release_source"]["observation_failures"],
        serde_json::json!([
            "repo_head_missing",
            "latest_postgres_migration_missing",
            "repo_dirty_missing"
        ])
    );
}

fn injected_backlog(
    pending: i64,
    dead_lettered: i64,
) -> crate::services::health_diagnostics::backlog_probe::InjectedBacklog {
    crate::services::health_diagnostics::backlog_probe::inject(
        crate::services::health_diagnostics::AutoQueueCleanupBacklog {
            pending,
            dead_lettered,
        },
    )
}

/// The standalone arm builds its JSON from scratch, so it is a second attachment site.
#[tokio::test]
async fn auto_queue_cleanup_backlog_is_served_from_both_health_response_arms() {
    let _injected = injected_backlog(1, 2);

    for registry in [
        Some(Arc::new(
            crate::services::discord::health::HealthRegistry::new(),
        )),
        None,
    ] {
        let detail = health_body("/health/detail", registry.clone()).await;
        assert!(detail.get("health_tmux_probe").is_none());
        assert_eq!(
            detail["auto_queue_cleanup"]["pending"],
            json!(1),
            "detail payload lost the cleanup backlog (registry present: {}): {detail}",
            registry.is_some()
        );
        assert_eq!(detail["auto_queue_cleanup"]["dead_lettered"], json!(2));

        let public = health_body("/health", registry.clone()).await;
        assert_eq!(
            public["auto_queue_cleanup"]["dead_lettered"],
            json!(2),
            "public payload lost the cleanup backlog (registry present: {}): {public}",
            registry.is_some()
        );
    }
}

#[tokio::test]
async fn public_auto_queue_cleanup_backlog_does_not_move_ok_or_degraded_reasons() {
    let registry = Arc::new(crate::services::discord::health::HealthRegistry::new());

    let quiet = {
        let _injected = injected_backlog(0, 0);
        health_body("/health", Some(registry.clone())).await
    };
    let parked = {
        let _injected = injected_backlog(9, 9);
        health_body("/health", Some(registry.clone())).await
    };

    assert_eq!(parked["auto_queue_cleanup"]["dead_lettered"], json!(9));
    assert_eq!(quiet["auto_queue_cleanup"]["dead_lettered"], json!(0));
    for field in ["ok", "status", "degraded", "degraded_reasons"] {
        assert_eq!(
            parked[field], quiet[field],
            "a parked cleanup backlog must not move `{field}`: a gauge that \
                 fails a deploy gate is a different change with different risk"
        );
    }
    assert!(
        parked["degraded_reasons"]
            .as_array()
            .expect("degraded_reasons is always an array on the public shape")
            .iter()
            .all(|reason| reason.as_str() != Some("auto_queue_cleanup_dead_lettered")),
        "no cleanup reason may appear on the axis that decides `ok`: {parked}"
    );
}

#[test]
fn public_auto_queue_cleanup_projection_is_count_only() {
    let public = public_health_json(json!({
        "status": "healthy",
        "auto_queue_cleanup": {
            "pending": 4,
            "dead_lettered": 5,
            "oldest_dead_lettered_run_id": "run-secret",
            "last_error": "connection string leaked here",
        }
    }));

    assert_eq!(public["auto_queue_cleanup"]["pending"], json!(4));
    assert_eq!(public["auto_queue_cleanup"]["dead_lettered"], json!(5));
    let block = public["auto_queue_cleanup"]
        .as_object()
        .expect("the public cleanup block is an object");
    assert_eq!(
        block.len(),
        2,
        "count-only: exactly `pending` and `dead_lettered` cross to the \
             unauthenticated shape, and a future detail field does not tag \
             along: {public}"
    );
}

/// A partial repair's skip reason surfaces as `registry_purge_skipped_reason`.
#[test]
fn registry_purge_decision_gates_on_request_and_fully_applied_repair() {
    assert_eq!(
        registry_purge_decision(false, "applied"),
        RegistryPurgeDecision::NotRequested
    );
    assert_eq!(
        registry_purge_decision(false, "partial_repair"),
        RegistryPurgeDecision::NotRequested
    );
    assert_eq!(
        registry_purge_decision(true, "applied"),
        RegistryPurgeDecision::Run
    );
    assert_eq!(
        registry_purge_decision(true, "partial_repair"),
        RegistryPurgeDecision::Skip("repair_not_fully_applied")
    );
}

#[test]
fn compute_fully_recovered_preserves_recovery_axis_when_runtime_degrades() {
    use super::compute_fully_recovered;
    use crate::services::discord::health;

    assert!(compute_fully_recovered(
        true,
        health::HealthStatus::Healthy,
        &[]
    ));

    let reasons_db = vec![json!("db_unavailable")];
    assert!(compute_fully_recovered(
        true,
        health::HealthStatus::Healthy,
        &reasons_db
    ));

    let reasons_outbox_disk = vec![
        json!("dispatch_outbox_oldest_pending_age:120"),
        json!("disk_low_free_bytes:104857600"),
    ];
    assert!(compute_fully_recovered(
        true,
        health::HealthStatus::Degraded,
        &reasons_outbox_disk
    ));

    assert!(compute_fully_recovered(
        true,
        health::HealthStatus::Unhealthy,
        &[]
    ));

    assert!(!compute_fully_recovered(
        false,
        health::HealthStatus::Healthy,
        &[]
    ));
}
