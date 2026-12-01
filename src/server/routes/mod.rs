#[cfg(test)]
mod agent_input_tests;
pub mod agents;
#[cfg(not(feature = "test-support"))]
mod agents_crud;
#[cfg(feature = "test-support")]
pub mod agents_crud;
#[cfg(not(feature = "test-support"))]
mod agents_input_result;
#[cfg(feature = "test-support")]
pub mod agents_input_result;
#[cfg(not(feature = "test-support"))]
mod agents_setup;
#[cfg(feature = "test-support")]
pub mod agents_setup;
#[cfg(not(feature = "test-support"))]
mod agents_turn_deliver;
#[cfg(feature = "test-support")]
pub mod agents_turn_deliver;
#[cfg(all(test, unix))]
pub(crate) use agents_turn_deliver::{DELIVERY_PROBE_FOR_TEST, DeliveryProbe};
#[cfg(not(feature = "test-support"))]
mod agents_turn_target;
#[cfg(feature = "test-support")]
pub mod agents_turn_target;
pub mod analytics;
#[cfg(test)]
mod api_transport_tests;
pub mod auth;
pub mod auto_queue;
pub mod automation_candidates;
pub mod campaigns;
pub mod claude_accounts_api;
pub mod cluster;
pub mod cron_api;
mod decisions;
#[cfg(test)]
mod decisions_tests;
pub mod departments;
pub mod discord;
pub mod dispatched_sessions;
pub mod dispatches;
pub mod dm_reply;
pub mod docs;
#[cfg(not(feature = "test-support"))]
mod domains;
#[cfg(feature = "test-support")]
pub mod domains;
#[cfg(not(feature = "test-support"))]
pub(crate) mod e2e_control;
#[cfg(feature = "test-support")]
pub mod e2e_control;
pub mod escalation;
#[cfg(not(feature = "test-support"))]
mod etag;
#[cfg(feature = "test-support")]
pub mod etag;
mod execution_requirements;
pub mod github;
pub mod github_dashboard;
pub mod health_api;
pub mod home_metrics;
pub mod hooks;
#[cfg(not(feature = "test-support"))]
mod imessage_input_notice;
#[cfg(feature = "test-support")]
pub mod imessage_input_notice;
#[cfg(all(test, unix))]
mod imessage_input_notice_tests;
#[cfg(not(feature = "test-support"))]
pub(crate) mod kakao_calendar;
#[cfg(feature = "test-support")]
pub mod kakao_calendar;
pub mod kanban;
pub mod kanban_repos;
mod maintenance;
pub mod memory_api;
pub mod message_outbox;
pub mod messages;
pub mod monitoring;
pub mod onboarding;
pub mod pipeline;
pub mod pr_summary;
#[cfg(not(feature = "test-support"))]
mod prompt_audit;
#[cfg(feature = "test-support")]
pub mod prompt_audit;
pub mod prompt_manifest_retention;
pub mod provider_auth_profiles;
pub mod provider_cli_api;
#[cfg(not(feature = "test-support"))]
mod queue_api;
#[cfg(feature = "test-support")]
pub mod queue_api;
pub mod receipt;
pub mod resume;
pub mod review_verdict;
pub mod reviews;
pub mod routines;
#[cfg(test)]
mod runtime_profile_tests;
// The literal test gate keeps the source censuses from reading this file as production.
#[cfg(test)]
#[cfg(unix)]
mod herdr_legacy_tests;
pub mod scheduled_messages;
#[cfg(not(feature = "test-support"))]
mod server_campaigns;
#[cfg(feature = "test-support")]
pub mod server_campaigns;
pub(crate) mod session_activity;
#[cfg(not(feature = "test-support"))]
mod session_evidence;
#[cfg(feature = "test-support")]
pub mod session_evidence;
pub mod settings;
mod skill_usage_analytics;
pub mod skills_api;
#[cfg(not(feature = "test-support"))]
pub(crate) mod skills_manifest_audit;
#[cfg(feature = "test-support")]
pub mod skills_manifest_audit;
pub mod stats;
pub mod termination_events;
#[cfg(not(feature = "test-support"))]
mod transcript_rotation;
#[cfg(feature = "test-support")]
pub mod transcript_rotation;
mod turn_lease;
// Herdr hosting exists only on unix; elsewhere the route is absent.
#[cfg(not(feature = "test-support"))]
#[cfg(unix)]
mod herdr_terminate;
#[cfg(feature = "test-support")]
#[cfg(unix)]
pub mod herdr_terminate;

#[cfg(test)]
#[path = "tests/auto_queue_preflight_harness_tests.rs"]
mod auto_queue_preflight_harness_tests;

#[cfg(test)]
mod auto_queue_admission_pg_tests;

#[cfg(test)]
mod auto_queue_lifecycle_pg_tests;

use axum::{
    Router,
    http::header::CONTENT_TYPE,
    response::{IntoResponse, Response},
};

#[cfg(any(test, feature = "test-support"))]
use std::sync::Arc;

#[cfg(any(test, feature = "test-support"))]
use crate::engine::PolicyEngine;
use crate::error::{AppError, ErrorCode};
use crate::services::discord::health::HealthRegistry;

/// Shared application state passed to all route handlers.
///
/// Defined in `crate::app_state` (a crate-root module below both `server` and
/// `services`) and bound here to the server's runtime registry, so every route
/// shares one concrete state while service-layer handlers reference it without
/// a service→server backflow (#3037).
pub type AppState = crate::app_state::AppState<HealthRegistry>;

pub(crate) type ApiRouter = Router<AppState>;

pub(crate) use self::ExplicitAuthMutationRoute as AuthRoute;
/// Shared route labels used by the boot audit and the handlers' auth gates.
pub use crate::services::explicit_auth_route::ExplicitAuthMutationRoute;

/// Mutation routes that gate themselves with `require_explicit_bearer_token`.
/// Kept in one place so the boot-time audit emits a complete inventory.
/// Order matches code-grep order for stable log output.
/// (#2257 concern 1 — operators need to see at startup which write
/// endpoints are mounted on a fail-open auth config.)
pub const EXPLICIT_AUTH_MUTATION_ROUTES: &[ExplicitAuthMutationRoute] = &[
    AuthRoute::KANBAN_REREVIEW,
    AuthRoute::KANBAN_BATCH_REREVIEW,
    AuthRoute::KANBAN_REOPEN,
    AuthRoute::KANBAN_FORCE_TRANSITION,
    AuthRoute::AUTO_QUEUE_SUBMIT_ORDER,
];

/// Mutation routes that fail closed unless an operator auth mechanism is
/// configured. These routes are still useful in the boot audit because they
/// explain why an endpoint may reject all callers on auth-less installs.
pub const FAIL_CLOSED_OPERATOR_MUTATION_ROUTES: &[&str] = &[];

/// Returns true when `host` resolves to a loopback interface (so the bound
/// control-plane is only reachable from the same machine). Accepts:
/// - the literal `localhost`, case-insensitively and tolerating the
///   trailing-dot FQDN form (`localhost.`, `LOCALHOST` — DNS-equivalent);
/// - bracketed/unbracketed IPv4 / IPv6 literals whose `is_loopback()` holds
///   (`127.0.0.0/8`, `::1`);
/// - IPv4-mapped IPv6 loopback (`::ffff:127.0.0.0/104`, i.e. the mapped
///   `127.0.0.0/8`), which `Ipv6Addr::is_loopback()` alone does NOT cover.
///
/// Anything else — `0.0.0.0`, `::` (all-interfaces), a LAN address, or an
/// unparseable string — is treated as non-loopback (fail-safe: unknown hosts
/// are assumed LAN-exposed, so the guard fires). (#3870)
pub fn is_loopback_host(host: &str) -> bool {
    let host = host.trim();
    // Hostname path: tolerate case and the DNS trailing-dot (`localhost.`).
    let hostname = host.strip_suffix('.').unwrap_or(host);
    if hostname.eq_ignore_ascii_case("localhost") {
        return true;
    }
    // IP-literal path: strip optional brackets around an IPv6 literal.
    let stripped = host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(host);
    match stripped.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => v4.is_loopback(),
        // `Ipv6Addr::is_loopback()` is only `::1`; also accept an IPv4-mapped
        // loopback (`::ffff:127.0.0.0/8`) by checking the embedded IPv4.
        Ok(std::net::IpAddr::V6(v6)) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        Err(_) => false,
    }
}

/// Startup bind-security decision (#3870). The control-plane auth middleware is
/// fail-open when `server.auth_token` is unset (`auth.rs` — no token means
/// pass-through), so binding a token-less server to a non-loopback interface
/// exposes the entire mutating control-plane (deploy gate, agent CRUD, dispatch
/// create) to the LAN with no auth.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindSecurityDecision {
    /// Bind to the requested host unchanged — it is either loopback, a token is
    /// configured, or the operator explicitly opted into insecure LAN exposure.
    BindRequested,
    /// Requested host is non-loopback AND no auth token is configured AND the
    /// operator did not opt in: downgrade the bind to loopback so the
    /// unauthenticated control-plane stays off the LAN. The server still boots
    /// and serves locally — this is graceful degradation, not a hard stop.
    ForcedLoopback { requested_host: String },
}

/// Resolves the host the HTTP control-plane should actually bind to, applying
/// the #3870 fail-closed guard. Returns `(effective_host, decision)`.
///
/// Force-loopback fires only for the precise dangerous combination
/// `non-loopback host + auth_token unset + no opt-in`. Loopback hosts, any
/// configured `auth_token`, or `allow_insecure_nonloopback_bind = true` all
/// bind the requested host unchanged. Pure + side-effect free so the startup
/// path can log/act on the decision and tests can assert it directly.
pub fn resolve_secure_bind_host(config: &crate::config::Config) -> (String, BindSecurityDecision) {
    let token_set = config
        .server
        .auth_token
        .as_deref()
        .map(str::trim)
        .is_some_and(|token| !token.is_empty());

    if is_loopback_host(&config.server.host)
        || token_set
        || config.server.allow_insecure_nonloopback_bind
    {
        return (
            config.server.host.clone(),
            BindSecurityDecision::BindRequested,
        );
    }

    (
        crate::config::ServerConfig::loopback(),
        BindSecurityDecision::ForcedLoopback {
            requested_host: config.server.host.clone(),
        },
    )
}

/// Emits a structured boot-time audit identifying whether the explicit-auth
/// mutation routes will fail-open with the current configuration. Called
/// once from `server::run` after the listener binds. Does NOT change
/// behavior — operators choose whether to add a token or restrict the
/// host/port; this only guarantees they get a clear signal in the logs.
///
/// Policy decision intentionally deferred: agentdesk control plane today
/// runs on a private loopback in single-operator deployments where neither
/// `server.auth_token` nor `kanban.manager_channel_id` is configured. A
/// hard-require would block those installs. See #2257.
pub fn audit_explicit_auth_routes_on_boot(config: &crate::config::Config) {
    let token_set = config
        .server
        .auth_token
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_some();
    let channel_set = config
        .kanban
        .manager_channel_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_some();
    if token_set || channel_set {
        tracing::info!(
            auth_token_configured = token_set,
            manager_channel_configured = channel_set,
            mutation_routes = EXPLICIT_AUTH_MUTATION_ROUTES.len(),
            fail_closed_operator_routes = ?FAIL_CLOSED_OPERATOR_MUTATION_ROUTES,
            "explicit-auth mutation routes will require Bearer token and/or x-channel-id"
        );
        return;
    }
    tracing::warn!(
        auth_token_configured = false,
        manager_channel_configured = false,
        mutation_routes = ?EXPLICIT_AUTH_MUTATION_ROUTES,
        fail_closed_operator_routes = ?FAIL_CLOSED_OPERATOR_MUTATION_ROUTES,
        host = %config.server.host,
        port = config.server.port,
        "FAIL-OPEN: neither server.auth_token nor kanban.manager_channel_id is configured — \
         the mutation_routes endpoints accept any caller that can reach the bind address; \
         fail_closed_operator_routes reject all callers until auth is configured. \
         Restrict the bind host (e.g. 127.0.0.1) or configure server.auth_token before exposing to untrusted clients. (#2257)"
    );
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", macro_export)]
macro_rules! __adk_upper_server_routes_audit_explicit_auth_routes_tests {
    () => {
#[cfg(test)]
mod audit_explicit_auth_routes_tests {
    use super::*;

    fn test_config() -> crate::config::Config {
        let mut config = crate::config::Config::default();
        config.server.host = "127.0.0.1".to_string();
        config.server.port = 8791;
        config
    }

    #[test]
    fn route_inventory_is_non_empty_and_named_uniquely() {
        assert!(!EXPLICIT_AUTH_MUTATION_ROUTES.is_empty());
        let mut sorted = EXPLICIT_AUTH_MUTATION_ROUTES.to_vec();
        sorted.sort();
        sorted.dedup();
        assert_eq!(
            sorted.len(),
            EXPLICIT_AUTH_MUTATION_ROUTES.len(),
            "duplicate label in EXPLICIT_AUTH_MUTATION_ROUTES — audit log will report misleading counts"
        );
        let mut sorted = FAIL_CLOSED_OPERATOR_MUTATION_ROUTES.to_vec();
        sorted.sort();
        sorted.dedup();
        assert_eq!(
            sorted.len(),
            FAIL_CLOSED_OPERATOR_MUTATION_ROUTES.len(),
            "duplicate label in FAIL_CLOSED_OPERATOR_MUTATION_ROUTES — audit log will report misleading counts"
        );
    }

    #[test]
    fn route_inventory_has_only_live_explicit_auth_mutations() {
        let labels: Vec<_> = EXPLICIT_AUTH_MUTATION_ROUTES
            .iter()
            .map(|route| (route.domain, route.operation))
            .collect();
        assert_eq!(
            labels,
            [
                ("kanban", "rereview"),
                ("kanban", "batch rereview"),
                ("kanban", "reopen"),
                ("kanban", "force-transition"),
                ("auto-queue", "submit_order"),
            ],
            "keep every live mutation gate and exclude the retired batch-transition"
        );
    }

    #[test]
    fn route_debug_format_matches_legacy_audit_string() {
        assert_eq!(
            format!("{:?}", AuthRoute::KANBAN_REOPEN),
            "\"kanban: reopen\""
        );
        assert_eq!(
            format!("{:?}", &EXPLICIT_AUTH_MUTATION_ROUTES[..2]),
            "[\"kanban: rereview\", \"kanban: batch rereview\"]"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn live_mutation_routes_enforce_explicit_auth_before_state_access() {
        use axum::{
            body::{Body, to_bytes},
            extract::ConnectInfo,
            http::{Request, StatusCode},
        };
        use tower::ServiceExt;

        // Pin the guard's config lookup to synthetic local fixtures. No pool,
        // listener, policy files, runtime config, or external services are used.
        let temp = tempfile::tempdir().unwrap();
        let config_path = temp.path().join("agentdesk.yaml");
        let _config_guard =
            crate::config::TestEnvVarGuard::set_path("AGENTDESK_CONFIG", &config_path);
        let _e2e_guard = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "AGENTDESK_E2E_CONTROL",
            std::ffi::OsStr::new("0"),
        );
        let mut config = test_config();
        config.data.dir = temp.path().join("data");
        config.policies.dir = temp.path().join("empty-policies");
        config.policies.hot_reload = false;
        std::fs::create_dir_all(&config.policies.dir).unwrap();
        let engine = crate::ke_engine_test_host::policy_engine(&config).unwrap();
        let routes = [
            ("/kanban-cards/card/rereview", "{}", "rereview"),
            (
                "/kanban-cards/batch-rereview",
                r#"{"issues":[1]}"#,
                "batch rereview",
            ),
            ("/kanban-cards/card/reopen", "{}", "reopen"),
            (
                "/kanban-cards/card/transition",
                r#"{"status":"ready"}"#,
                "force-transition",
            ),
            ("/queue/runs/run/order", r#"{"order":[1]}"#, "submit_order"),
        ];

        for (token_required, channel_required) in
            [(true, false), (false, true), (true, true), (false, false)]
        {
            config.server.auth_token = token_required.then(|| "slice-a-token".to_string());
            config.kanban.manager_channel_id =
                channel_required.then(|| "slice-a-channel".to_string());
            // `Serialize` redacts auth_token for the wire; write it into the raw
            // fixture the way `config::save_to_path` does for the real file.
            let mut fixture = serde_json::to_value(&config).unwrap();
            fixture["server"]["auth_token"] = serde_json::json!(config.server.auth_token);
            std::fs::write(&config_path, serde_yaml::to_string(&fixture).unwrap()).unwrap();
            let state = AppState {
                pg_pool: None,
                engine: engine.clone(),
                config: Arc::new(config.clone()),
                broadcast_tx: crate::eventbus::new_broadcast(),
                batch_buffer: Default::default(),
                health_registry: None,
                cluster_instance_id: None,
            };
            let app = Router::new()
                .merge(domains::access::router(state.clone()))
                .merge(domains::kanban::router(state.clone()))
                .merge(domains::ops::router(state.clone()))
                .with_state(state);

            for (path, body, operation) in routes {
                for bearer in [None, Some("wrong-token"), Some("slice-a-token")] {
                    for channel in [None, Some("wrong-channel"), Some("slice-a-channel")] {
                        let mut request = Request::builder()
                            .method("POST")
                            .uri(path)
                            .header("content-type", "application/json")
                            .header("origin", "http://127.0.0.1:8791");
                        if let Some(bearer) = bearer {
                            request = request.header("authorization", format!("Bearer {bearer}"));
                        }
                        if let Some(channel) = channel {
                            request = request.header("x-channel-id", channel);
                        }
                        let mut request = request.body(Body::from(body)).unwrap();
                        // General auth accepts this same-origin loopback peer;
                        // the handler must still enforce its explicit gate.
                        request.extensions_mut().insert(ConnectInfo(
                            "127.0.0.1:12345".parse::<std::net::SocketAddr>().unwrap(),
                        ));
                        let response = app.clone().oneshot(request).await.unwrap();
                        let failure = if token_required && bearer != Some("slice-a-token") {
                            Some("explicit Bearer token")
                        } else if channel_required && channel != Some("slice-a-channel") {
                            Some("PMD channel authorization")
                        } else {
                            None
                        };
                        assert_eq!(
                            response.status(),
                            if failure.is_some() {
                                StatusCode::UNAUTHORIZED
                            } else {
                                StatusCode::SERVICE_UNAVAILABLE
                            },
                            "{path}: token_required={token_required}, channel_required={channel_required}, bearer={bearer:?}, channel={channel:?}"
                        );
                        if let Some(failure) = failure {
                            let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
                            let message = std::str::from_utf8(&bytes).unwrap();
                            assert!(
                                message.contains(&format!("{operation} requires {failure}")),
                                "{message}"
                            );
                        }
                    }
                }
            }

            let public = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/auth/session")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(public.status(), StatusCode::OK);
            let retired = app
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/kanban-cards/batch-transition")
                        .header("authorization", "Bearer slice-a-token")
                        .header("x-channel-id", "slice-a-channel")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            // The remaining /kanban-cards/{id} resource matches this path,
            // but exposes no POST method after bulk transition was retired.
            assert_eq!(retired.status(), StatusCode::METHOD_NOT_ALLOWED);
        }
    }

    #[test]
    fn audit_runs_without_panic_for_all_config_combos() {
        // We can't observe tracing output without a test subscriber, but the
        // function must remain panic-free across every combination so the
        // boot path stays robust. (#2257)
        let mut none_set = test_config();
        none_set.server.auth_token = None;
        none_set.kanban.manager_channel_id = None;
        audit_explicit_auth_routes_on_boot(&none_set);

        let mut token_only = test_config();
        token_only.server.auth_token = Some("secret".to_string());
        token_only.kanban.manager_channel_id = None;
        audit_explicit_auth_routes_on_boot(&token_only);

        let mut channel_only = test_config();
        channel_only.server.auth_token = None;
        channel_only.kanban.manager_channel_id = Some("123".to_string());
        audit_explicit_auth_routes_on_boot(&channel_only);

        let mut both = test_config();
        both.server.auth_token = Some("secret".to_string());
        both.kanban.manager_channel_id = Some("123".to_string());
        audit_explicit_auth_routes_on_boot(&both);
    }

    #[test]
    fn empty_strings_are_treated_as_unset() {
        // #2257: defense against config files that ship empty strings
        // (e.g., `auth_token: ""`) — those must NOT count as "configured".
        let mut config = test_config();
        config.server.auth_token = Some("   ".to_string());
        config.kanban.manager_channel_id = Some("".to_string());
        audit_explicit_auth_routes_on_boot(&config);
    }
}
    };
}
#[cfg(test)]
__adk_upper_server_routes_audit_explicit_auth_routes_tests!();

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", macro_export)]
macro_rules! __adk_upper_server_routes_bind_security_tests {
    () => {
#[cfg(test)]
mod bind_security_tests {
    //! #3870 — startup must fail closed (force-loopback) for the precise
    //! combination of a non-loopback bind host with no `server.auth_token`,
    //! and must NOT downgrade loopback hosts or hosts that have a token (or an
    //! explicit insecure opt-in). Acceptance criterion: the guard fires for
    //! `(non-loopback host, auth_token = None)` and does NOT fire for loopback
    //! or for `non-loopback + token-set`.
    use super::*;

    fn config_with(host: &str, token: Option<&str>, allow_insecure: bool) -> crate::config::Config {
        let mut config = crate::config::Config::default();
        config.server.host = host.to_string();
        config.server.port = 8791;
        config.server.auth_token = token.map(str::to_string);
        config.server.allow_insecure_nonloopback_bind = allow_insecure;
        config
    }

    #[test]
    fn loopback_host_classification() {
        for host in [
            "127.0.0.1",
            "127.0.0.53",
            "127.255.255.254", // 127.0.0.0/8 upper edge
            "localhost",
            "LOCALHOST",
            "localhost.",  // trailing-dot FQDN form (DNS-equivalent)
            "LocalHost.",  // case + trailing dot together
            " localhost ", // surrounding whitespace
            "::1",
            "[::1]",
            "::ffff:127.0.0.1", // IPv4-mapped loopback
            "::ffff:127.1.2.3", // IPv4-mapped, still inside 127.0.0.0/8
            "[::ffff:127.0.0.1]",
        ] {
            assert!(is_loopback_host(host), "{host} should be loopback");
        }
        for host in [
            "0.0.0.0",
            "::",                 // all-interfaces IPv6 — must stay non-loopback
            "::ffff:0.0.0.0",     // IPv4-mapped all-interfaces
            "::ffff:192.168.1.1", // IPv4-mapped LAN address
            "192.168.1.10",
            "10.0.0.5",
            "example.com",
            "localhostx", // not localhost
            "",
            "  ",
        ] {
            assert!(!is_loopback_host(host), "{host} should be non-loopback");
        }
    }

    #[test]
    fn nonloopback_without_token_is_forced_to_loopback() {
        // The dangerous combination — the guard MUST fire.
        for host in ["0.0.0.0", "::", "192.168.1.10"] {
            let config = config_with(host, None, false);
            let (effective, decision) = resolve_secure_bind_host(&config);
            assert_eq!(
                decision,
                BindSecurityDecision::ForcedLoopback {
                    requested_host: host.to_string(),
                },
                "{host} + no token must force loopback"
            );
            assert!(
                is_loopback_host(&effective),
                "{host} downgrade must bind a loopback address, got {effective}"
            );
        }
    }

    #[test]
    fn empty_token_string_counts_as_unset_and_forces_loopback() {
        // `auth_token: ""`/whitespace must NOT count as configured (mirrors the
        // audit's empty-string handling) — still the dangerous combination.
        let config = config_with("0.0.0.0", Some("   "), false);
        let (effective, decision) = resolve_secure_bind_host(&config);
        assert_eq!(
            decision,
            BindSecurityDecision::ForcedLoopback {
                requested_host: "0.0.0.0".to_string(),
            }
        );
        assert!(is_loopback_host(&effective));
    }

    #[test]
    fn loopback_host_is_never_downgraded() {
        // No token, but already loopback — guard must NOT fire (no false alarm).
        for host in ["127.0.0.1", "localhost", "::1"] {
            let config = config_with(host, None, false);
            let (effective, decision) = resolve_secure_bind_host(&config);
            assert_eq!(
                decision,
                BindSecurityDecision::BindRequested,
                "{host} is loopback — guard must not fire"
            );
            assert_eq!(effective, host, "loopback host must bind unchanged");
        }
    }

    #[test]
    fn loopback_notation_edges_are_not_force_downgraded() {
        // Codex review (#3870): non-`is_loopback()` loopback notations must not
        // over-fire the guard onto an already-loopback config (no token set).
        // `localhost.` (trailing-dot FQDN) and IPv4-mapped IPv6 loopback both
        // resolve to loopback and must bind unchanged.
        for host in [
            "localhost.",
            "LocalHost.",
            "::ffff:127.0.0.1",
            "[::ffff:127.0.0.1]",
        ] {
            let config = config_with(host, None, false);
            let (effective, decision) = resolve_secure_bind_host(&config);
            assert_eq!(
                decision,
                BindSecurityDecision::BindRequested,
                "{host} is a loopback notation — guard must NOT fire"
            );
            assert_eq!(effective, host, "{host} must bind unchanged");
        }
    }

    #[test]
    fn all_interfaces_hosts_still_force_loopback() {
        // Regression guard for the edge fix above: the IPv4/IPv6 all-interfaces
        // wildcards and IPv4-mapped non-loopback must STILL force loopback when
        // no token is set — the security behavior is unchanged.
        for host in ["0.0.0.0", "::", "::ffff:192.168.1.1"] {
            let config = config_with(host, None, false);
            let (effective, decision) = resolve_secure_bind_host(&config);
            assert_eq!(
                decision,
                BindSecurityDecision::ForcedLoopback {
                    requested_host: host.to_string(),
                },
                "{host} is non-loopback — guard must still fire"
            );
            assert!(is_loopback_host(&effective));
        }
    }

    #[test]
    fn nonloopback_with_token_binds_requested_host() {
        // A configured token closes the fail-open, so LAN exposure is allowed.
        let config = config_with("0.0.0.0", Some("s3cret"), false);
        let (effective, decision) = resolve_secure_bind_host(&config);
        assert_eq!(decision, BindSecurityDecision::BindRequested);
        assert_eq!(
            effective, "0.0.0.0",
            "token-set non-loopback must bind as requested"
        );
    }

    #[test]
    fn explicit_insecure_optin_binds_requested_host() {
        // Escape hatch: operator knowingly exposes a token-less control-plane.
        let config = config_with("0.0.0.0", None, true);
        let (effective, decision) = resolve_secure_bind_host(&config);
        assert_eq!(decision, BindSecurityDecision::BindRequested);
        assert_eq!(effective, "0.0.0.0");
    }
}
    };
}
#[cfg(test)]
__adk_upper_server_routes_bind_security_tests!();

#[cfg(any(test, feature = "test-support"))]
pub fn api_router_with_pg(
    engine: PolicyEngine,
    config: crate::config::Config,
    broadcast_tx: crate::eventbus::BroadcastTx,
    batch_buffer: crate::eventbus::BatchBuffer,
    health_registry: Option<Arc<HealthRegistry>>,
    pg_pool: Option<sqlx::PgPool>,
) -> Router {
    api_router_with_pg_and_cluster(
        engine,
        config,
        broadcast_tx,
        batch_buffer,
        health_registry,
        pg_pool,
        None,
    )
}

#[cfg(any(test, feature = "test-support"))]
pub fn api_router_with_pg_and_cluster(
    engine: PolicyEngine,
    config: crate::config::Config,
    broadcast_tx: crate::eventbus::BroadcastTx,
    batch_buffer: crate::eventbus::BatchBuffer,
    health_registry: Option<Arc<HealthRegistry>>,
    pg_pool: Option<sqlx::PgPool>,
    cluster_instance_id: Option<String>,
) -> Router {
    let state = AppState {
        pg_pool,
        engine,
        config: Arc::new(config),
        broadcast_tx,
        batch_buffer,
        health_registry,
        cluster_instance_id,
    };

    let access = super::dashboard_auth::DashboardAccess::new(&state.config);
    api_router_with_dashboard_access(state, access)
}

macro_rules! __adk_probe_item_750_1 {
    ($__vis0:vis) => {
$__vis0 fn api_router_with_dashboard_access(
    state: AppState,
    access: super::dashboard_auth::DashboardAccess,
) -> Router {
    crate::services::discord::monitoring_status::spawn_expiry_sweeper(
        crate::services::monitoring_store::global_monitoring_store(),
        state.health_registry.clone(),
    );

    compose_api_router(state.clone())
        .with_state(state)
        .layer(axum::Extension(access))
        .layer(tower_http::compression::CompressionLayer::new())
        .layer(axum::middleware::from_fn(
            crate::logging::intake_timing::api_trace_middleware,
        ))
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_750_1!(pub(super));
#[cfg(feature = "test-support")]
__adk_probe_item_750_1!(pub);

macro_rules! __adk_probe_item_768_1 {
    ($__vis0:vis) => {
$__vis0 fn compose_api_router(state: AppState) -> ApiRouter {
    let runtime = Router::new()
        .merge(domains::access::router(state.clone()))
        .merge(domains::runtime::router(state.clone()));
    if !state.config.cluster.runtime_profile.modules().admin_api {
        return runtime;
    }
    runtime
        .merge(domains::onboarding::router(state.clone()))
        .merge(domains::agents::router(state.clone()))
        .merge(domains::analytics::router(state.clone()))
        .merge(domains::kanban::router(state.clone()))
        .merge(domains::reviews::router(state.clone()))
        .merge(domains::ops::router(state.clone()))
        .merge(domains::integrations::router(state.clone()))
        .merge(domains::admin::router(state))
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_768_1!();
#[cfg(feature = "test-support")]
__adk_probe_item_768_1!(pub);

pub(super) fn public_api_domain(router: ApiRouter) -> ApiRouter {
    router.layer(axum::middleware::map_response(error_envelope_middleware))
}

pub(super) fn protected_api_domain(router: ApiRouter, state: AppState) -> ApiRouter {
    router
        // Authentication must not wrap the fallback of merged routers.
        .route_layer(axum::middleware::from_fn_with_state(
            state,
            auth::auth_middleware,
        ))
        .layer(axum::middleware::map_response(error_envelope_middleware))
}

async fn error_envelope_middleware(response: Response) -> Response {
    if response.status().is_server_error() && !response_is_json(&response) {
        let message = response
            .status()
            .canonical_reason()
            .unwrap_or("internal server error")
            .to_ascii_lowercase();
        return AppError::new(response.status(), ErrorCode::Internal, message).into_response();
    }

    response
}

fn response_is_json(response: &Response) -> bool {
    response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.starts_with("application/json"))
        .unwrap_or(false)
}

#[cfg(all(test, unix))]
pub(crate) use herdr_terminate::tests::app as herdr_terminate_test_app;

#[cfg(test)]
pub(crate) use queue_api::forwarding_tests::{
    app_with as cancel_route_test_app, post as cancel_route_test_post,
};

#[cfg(test)]
pub(crate) use agents_turn_target::codex_replacement_start_conflict_for_test;
