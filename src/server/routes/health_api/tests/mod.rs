use super::{RegistryPurgeDecision, discord_send_caller_class, registry_purge_decision};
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
    let tx = crate::eventbus::new_broadcast();
    let buf = crate::eventbus::spawn_batch_flusher(tx.clone());
    crate::server::routes::api_router_with_pg(config, tx, buf, health_registry, None)
}

fn control_request(peer: &str) -> Request<Body> {
    control_request_for("/discord/send", peer, r#"{"content":"hello"}"#)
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

pub(super) fn public_health_json(json: serde_json::Value) -> serde_json::Value {
    let mut public =
        serde_json::to_value(super::public_projection::public_health_projection(&json))
            .expect("public health serializes");
    for field in [
        "startup_status",
        "startup_degraded",
        "startup_degraded_reasons",
    ] {
        if let Some(value) = json.get(field) {
            public[field] = value.clone();
        }
    }
    public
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
        "degraded_reasons": ["provider:codex:recovering_channels:2"],
    }));

    assert_eq!(public["status"], "degraded");
    assert_eq!(public["version"], "0.1.2");
    assert_eq!(public["db"], true);
    assert_eq!(public["dashboard"], false);
    assert_eq!(public["degraded"], true);
    assert!(public.get("providers").is_none());
    assert!(public.get("mailboxes").is_none());
    assert!(public.get("config_audit").is_none());
    assert_eq!(
        public["degraded_reasons"],
        json!(["provider:codex:recovering_channels:2"])
    );
}

#[test]
fn public_health_json_degraded_iff_reasons_nonempty() {
    let degraded = public_health_json(json!({
        "status": "degraded",
        "version": "0.1.2",
        "db": false,
        "dashboard": true,
        "server_up": true,
        "degraded_reasons": ["db_unavailable", "provider:claude:recovering_channels:1"],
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
        json!(["db_unavailable", "provider:claude:recovering_channels:1"])
    );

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

#[test]
fn public_health_json_sanitizes_provider_ids_including_colons() {
    let cases: &[(&str, &str, &[&str], &str)] = &[
        (
            "prod-mini-01",
            "disconnected",
            &["prod-mini-01"],
            "provider:unsupported:disconnected",
        ),
        (
            "prod-mini-01:customerA",
            "disconnected",
            &["prod-mini-01", "customerA"],
            "provider:unsupported:disconnected",
        ),
        (
            "a:b:c",
            "restart_pending",
            &["a:b:c"],
            "provider:unsupported:restart_pending",
        ),
        (
            "",
            "reconcile_in_progress",
            &[],
            "provider:unsupported:reconcile_in_progress",
        ),
        (
            "기밀-🤖\u{7}\u{202e}HOSTSECRET",
            "disconnected",
            &["기밀", "🤖", "HOSTSECRET"],
            "provider:unsupported:disconnected",
        ),
        (
            "evil:host",
            "recovering_channels:7",
            &["evil", "host"],
            "provider:unsupported:recovering_channels:7",
        ),
        (
            "codex:leak",
            "disconnected",
            &["leak"],
            "provider:unsupported:disconnected",
        ),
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

    let mixed = public_health_json(json!({
        "status": "unhealthy", "version": "0.1.2", "db": false,
        "dashboard": true, "server_up": true,
        "degraded_reasons": [
            "provider:codex:recovering_channels:2",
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
            "provider:codex:recovering_channels:2",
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
            "provider:unsupported:reconcile_stalled",
            "gateway_standby",
        ])
    );
    assert!(!public.to_string().contains("prod-mini-01"));
}

#[test]
fn health_routes_keep_original_warning_count_after_backlog_recovery() {
    let root = tempfile::tempdir().unwrap();
    let _env = EnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());
    let dir = root.path().join("runtime");
    std::fs::create_dir_all(dir.join("doctor/startup")).unwrap();
    std::fs::write(dir.join("dcserver.pid"), "12345").unwrap();
    let path = crate::cli::doctor::startup::latest_startup_artifact_path().unwrap();
    let report = json!({
        "summary": {"failed": 0, "warned": 2},
        "checks": [
            {"status": "warn", "evidence": {"degraded_reasons": [
                {"raw": "provider:codex:deferred_hooks_backlog:1"}
            ]}},
            {"status": "warn", "id": "disk"}
        ]
    });
    std::fs::write(path, report.to_string()).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let registry = Arc::new(crate::services::discord::health::HealthRegistry::new());
    for uri in ["/health", "/health/detail"] {
        let body = runtime.block_on(health_body(uri, Some(registry.clone())));
        assert_eq!(body["latest_startup_doctor"]["warned_count"], 2);
        assert_eq!(body["startup_status"], "doctor_warned");
        assert_eq!(
            body["startup_degraded_reasons"],
            json!(["startup_doctor_warned:1"])
        );
        let standalone = runtime.block_on(health_body(uri, None));
        assert_eq!(
            standalone["startup_degraded_reasons"],
            json!(["startup_doctor_warned:2"])
        );
    }
}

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
        assert_eq!(body["release_source"]["deployed_repo_dirty"], "false");
        assert!(body["release_source"].get("node_hostname").is_none());
    }

    let detail = runtime.block_on(health_body("/health/detail", None));
    assert!(detail["release_source"]["node_hostname"].is_string());
}

#[test]
fn public_health_exposes_rollout_flag_source_on_both_assembly_points() {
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
