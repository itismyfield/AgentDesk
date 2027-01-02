#[cfg(test)]
mod agent_input_tests;
mod agent_telemetry;
pub mod agents;
mod agents_crud;
mod agents_input_result;
mod agents_remote_requests;
mod agents_setup;
mod agents_turn_deliver;
pub(super) use agents_turn_deliver::channel::start as start_imessage;
pub(in crate::server) mod agents_turn_target {
    pub(super) use adk_chat::agents_turn_target::*;
    pub(in crate::server) mod rotation;
}
pub mod analytics;
mod api_friction;
#[cfg(test)]
mod api_transport_tests;
pub mod auth;
mod calendar;
pub mod campaigns;
mod channel_clear_api;
pub mod claude_accounts_api;
pub mod cluster;
mod decision_api;
mod decision_inbox;
mod decisions;
#[cfg(test)]
mod decisions_tests;
pub(crate) mod desktop_handoff;
pub mod discord;
pub mod dispatched_sessions;
pub mod docs;
mod domains;
mod e2e_continuous;
pub(crate) mod e2e_control;
pub(super) mod etag;
mod execution_requirements;
pub mod github;
pub mod health_api;
mod imessage_input_notice;
#[cfg(all(test, unix))]
mod imessage_input_notice_tests;
pub mod memory_api;
mod mobile;
mod my_tasks;
pub mod onboarding;
mod personal_site;
mod projects;
mod prompt_audit;
pub mod prompt_manifest_retention;
pub mod provider_auth_profiles;
pub mod provider_cli_api;
mod queue_api;
mod queued_inputs_api;
pub mod receipt;
mod release_notes;
pub(super) mod request_actor;
mod respond;
mod route_calls;
pub mod routines;
#[cfg(test)]
mod runtime_profile_tests;
mod session_evidence;
#[cfg(unix)]
#[cfg(unix)]
mod session_termination;
pub mod settings;
mod skill_usage_analytics;
pub mod skills_api;
pub mod stats;
mod telemetry_latency;
mod user_session;
mod users;

use axum::{
    RequestPartsExt, Router,
    http::{header::CONTENT_TYPE, request::Parts},
    response::{IntoResponse, Response},
    routing::MethodRouter,
};

#[cfg(test)]
use std::sync::Arc;

use crate::error::{AppError, ErrorCode};
use crate::services::chat::status::HealthRegistry;
use crate::utils::loopback_url::is_loopback_host;
use adk_runtime::services::transcript_view::LiveTranscriptView;

pub type AppState = crate::app_state::AppState<HealthRegistry>;

impl agents::LiveTurns for HealthRegistry {
    async fn live_turns(
        &self,
        provider: &crate::domain::provider::ProviderKind,
        channel: u64,
        after: Option<u64>,
    ) -> (Vec<LiveTranscriptView>, Option<String>) {
        HealthRegistry::live_turns(self, provider, channel, after).await
    }
}

pub(crate) type ApiRouter = Router<AppState>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindSecurityDecision {
    BindRequested,
    ForcedLoopback { requested_host: String },
}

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

#[cfg(test)]
mod bind_security_tests {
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
    fn nonloopback_without_token_is_forced_to_loopback() {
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
}

#[cfg(test)]
pub use api_transport_tests::{api_router_with_pg, listeners_with_pg, listeners_with_pg_on};

pub(super) fn api_router_with_dashboard_access(
    state: AppState,
    access: super::dashboard_auth::DashboardAccess,
) -> Router {
    let rule = access.clone();
    let origin = request_actor::OriginRule::new(move |headers| rule.request_origin(headers).ok());
    compose_api_router(state.clone())
        .with_state(state)
        .route_layer(axum::middleware::map_request(route_calls::count))
        .layer(axum::Extension(origin))
        .layer(axum::Extension(access))
        .layer(tower_http::compression::CompressionLayer::new())
        .layer(axum::middleware::from_fn(
            crate::logging::intake_timing::api_trace_middleware,
        ))
}

async fn mark_device_dashboard_action(
    mut request: axum::extract::Request,
) -> axum::extract::Request {
    if request
        .extensions()
        .get::<request_actor::DeviceUser>()
        .is_some()
    {
        request
            .extensions_mut()
            .insert(crate::api_caller_observability::DashboardAction);
    }
    request
}

pub(super) fn device_router(
    state: AppState,
    access: super::dashboard_auth::DashboardAccess,
    ticket: MethodRouter<AppState>,
    socket: MethodRouter<AppState>,
) -> Router {
    let dashboard =
        request_actor::DashboardState::new(state.pg_pool.clone(), state.config.discord.owner_id);
    let opened = domains::runtime::device_routes(
        state.config.mobile.access,
        dashboard.clone(),
        ticket,
        socket,
    );
    let phone = mobile::Mobile::new(dashboard, state.config.mobile.clone(), None);
    let rule = access.clone();
    let origin = request_actor::OriginRule::new(move |headers| rule.request_origin(headers).ok());
    let router = opened
        .into_iter()
        .fold(Router::new(), |router, (path, handler)| {
            router.route(path, handler)
        });
    let router = if state.config.mobile.access >= crate::config::MobileAccess::Talk {
        router.route_layer(axum::middleware::map_request(mark_device_dashboard_action))
    } else {
        router
    };
    router
        .method_not_allowed_fallback(|| async { mobile::route_not_allowed() })
        .fallback(|| async { mobile::route_not_allowed() })
        .with_state(state)
        .layer(axum::Extension(origin))
        .layer(axum::Extension(access))
        .layer(axum::middleware::map_request(route_calls::count))
        .layer(axum::middleware::from_fn_with_state(
            phone,
            mobile::device_gate,
        ))
        .layer(tower_http::compression::CompressionLayer::new())
        .layer(axum::middleware::map_response(
            |mut response: Response| async {
                let no_store = axum::http::HeaderValue::from_static("private, no-store");
                response
                    .headers_mut()
                    .insert(axum::http::header::CACHE_CONTROL, no_store);
                response
            },
        ))
}

fn compose_api_router(state: AppState) -> ApiRouter {
    let runtime = Router::new()
        .merge(domains::access::router(state.clone()))
        .merge(domains::runtime::router(state.clone()))
        .merge(domains::analytics::router(state.clone()));
    if !state.config.cluster.runtime_profile.modules().admin_api {
        return runtime;
    }
    runtime
        .merge(domains::onboarding::router(state.clone()))
        .merge(domains::agents::router(state.clone()))
        .merge(domains::ops::router(state.clone()))
        .merge(domains::integrations::router(state.clone()))
        .merge(domains::admin::router(state))
}

pub(super) fn public_api_domain(router: ApiRouter) -> ApiRouter {
    router.layer(axum::middleware::map_response(error_envelope_middleware))
}

pub(super) fn protected_api_domain(router: ApiRouter, state: AppState) -> ApiRouter {
    router
        .route_layer(axum::middleware::from_fn_with_state(
            state,
            auth::auth_middleware,
        ))
        .layer(axum::middleware::map_response(error_envelope_middleware))
}

pub(super) fn local_api_domain(router: ApiRouter, state: AppState) -> ApiRouter {
    router.route_layer(axum::middleware::from_extractor_with_state::<
        auth::HumanInputCaller,
        _,
    >(state))
}

async fn is_local_operator(parts: &mut Parts, state: &AppState) -> bool {
    parts
        .extract_with_state::<auth::HumanInputCaller, _>(state)
        .await
        .is_ok()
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
pub(crate) use session_termination::tests::app as session_termination_test_app;

#[cfg(test)]
pub(crate) use queue_api::forwarding_tests::{
    app_with as cancel_route_test_app, post as cancel_route_test_post,
};

async fn watcher_snapshot(
    registry: Option<&HealthRegistry>,
    provider: Option<&crate::domain::provider::ProviderKind>,
    channel: u64,
) -> Option<crate::services::chat::status::WatcherStateSnapshot> {
    let registry = registry?;
    match provider {
        Some(provider) => {
            registry
                .snapshot_watcher_state_for_provider(provider, channel)
                .await
        }
        None => registry.snapshot_watcher_state(channel).await,
    }
}

fn channel_registry(state: &AppState) -> Result<&HealthRegistry, respond::Reply> {
    state
        .health_registry
        .as_deref()
        .ok_or_else(respond::registry_unavailable)
}

fn pg_pool(state: &AppState) -> crate::error::AppResult<&sqlx::PgPool> {
    state.pg_pool_ref().ok_or_else(|| {
        AppError::new(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Config,
            "postgres unavailable",
        )
    })
}
