use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::{
    Router,
    http::header,
    response::Html,
    routing::{get, post},
};

use super::{dashboard_auth::DashboardAccess, dashboard_provision, routes, ws};
use routes::request_actor::DashboardState;

pub(super) mod browser_guard;
pub(super) mod cluster_setup;
pub(super) mod host_allowlist;
mod peer_filter;

pub(super) fn router(
    state: routes::AppState,
    dashboard_dir: &Path,
    include_hook_receiver: bool,
) -> (Router, Option<Router>) {
    let dashboard_enabled = state.config.cluster.runtime_profile.modules().dashboard;
    let peer_filter = peer_filter::PeerFilter::new(state.config.server.peer_filter);
    let browser_guard = browser_guard::BrowserGuard::new(&state.config);
    let access = DashboardAccess::new(&state.config)
        .with_browser_guard(browser_guard.clone())
        .with_devices(DashboardState::new(
            state.pg_pool.clone(),
            state.config.discord.owner_id,
        ));
    let devices = (dashboard_enabled && state.config.mobile.listen_port.is_some()).then(|| {
        let access = access.clone().devices_only();
        let socket = get(ws::ws_handler).with_state((state.broadcast_tx.clone(), access.clone()));
        let ticket = post(routes::auth::issue_ws_ticket);
        routes::device_router(state.clone(), access, ticket, socket)
    });
    let mut app = Router::new();
    if dashboard_enabled {
        app = app.route(
            "/ws",
            get(ws::ws_handler).with_state((state.broadcast_tx.clone(), access.clone())),
        );
    }
    app = app.nest(
        "/api",
        routes::api_router_with_dashboard_access(state.clone(), access)
            .fallback(|| async { axum::http::StatusCode::NOT_FOUND }),
    );
    if include_hook_receiver {
        crate::services::claude_tui::hook_server::install_failed_stop(
            crate::services::tui_o::writer::physical_end::prepare_failure,
        );
        crate::services::claude_tui::readiness::install_failed_opener(
            crate::services::tui_o::writer::physical_end::failed_opener,
        );
        let guide = crate::services::chat::prompt::session_guide(state.health_registry.clone());
        app = app.merge(
            crate::services::claude_tui::hook_server::hook_receiver_router(guide).route_layer(
                axum::middleware::from_fn_with_state(state, routes::auth::auth_middleware),
            ),
        );
    }
    let app = if dashboard_enabled {
        dashboard_provision::serve_dashboard(app, dashboard_dir)
    } else {
        app.route("/", get(runner_entry))
            .route("/settings", get(runner_entry))
    };
    let app = session_cache_policy(peer_filter.wrap(browser_guard.wrap(app)), "/api/");
    (app, devices)
}

fn api_domain<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    path.strip_prefix(prefix)?.split('/').next()
}

pub(super) fn session_cache_policy(app: Router, root: &'static str) -> Router {
    app.layer(axum::middleware::map_response(
        move |uri: axum::http::Uri, mut response: axum::response::Response| async move {
            if matches!(
                api_domain(uri.path(), root),
                Some("user-session" | "mobile")
            ) {
                response.headers_mut().insert(
                    header::CACHE_CONTROL,
                    header::HeaderValue::from_static("no-store"),
                );
            }
            response
        },
    ))
}

async fn runner_entry() -> impl axum::response::IntoResponse {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Html(include_str!("../../assets/runner-entry.html")),
    )
}

#[cfg(test)]
mod tests;

const WARN_INTERVAL: Duration = Duration::from_secs(60);
const MAX_WARN_KEYS: usize = 1024;

fn should_warn<K: Eq + std::hash::Hash>(warnings: &Mutex<HashMap<K, Instant>>, key: K) -> bool {
    let now = Instant::now();
    let Ok(mut last_warned) = warnings.lock() else {
        return true;
    };
    if last_warned
        .get(&key)
        .is_some_and(|at| now.duration_since(*at) < WARN_INTERVAL)
    {
        return false;
    }
    if last_warned.len() >= MAX_WARN_KEYS {
        last_warned.clear();
    }
    last_warned.insert(key, now);
    true
}

fn redact_hook_path(path: &str) -> &str {
    match path
        .strip_prefix("/api/routines/")
        .and_then(|rest| rest.split_once('/'))
    {
        Some((_, suffix)) if suffix.starts_with("hook/") => "/api/routines/{id}/hook/***",
        _ => path,
    }
}
