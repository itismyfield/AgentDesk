use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use axum::{
    Json, Router,
    extract::{ConnectInfo, Request, State},
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
};

use crate::config::PeerFilterMode;

#[derive(Clone)]
pub(super) struct PeerFilter {
    mode: PeerFilterMode,
    flagged_total: Arc<AtomicU64>,
    last_warned: Arc<Mutex<HashMap<IpAddr, Instant>>>,
}

impl PeerFilter {
    pub(super) fn new(mode: PeerFilterMode) -> Self {
        Self {
            mode,
            flagged_total: Arc::default(),
            last_warned: Arc::default(),
        }
    }

    pub(super) fn wrap(self, router: Router) -> Router {
        if self.mode == PeerFilterMode::Off {
            return router;
        }
        router.layer(axum::middleware::from_fn_with_state(self, filter))
    }
}

async fn filter(State(filter): State<PeerFilter>, mut req: Request, next: Next) -> Response {
    let Some(socket) = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0)
    else {
        return next.run(req).await;
    };
    let peer = socket.ip();
    if peer.to_canonical().is_loopback() || crate::cluster_join::is_tailnet_ip(peer) {
        if super::cluster_setup::matches_path(req.uri().path())
            && filter.mode == PeerFilterMode::TailnetOnly
            && !matches!(socket, SocketAddr::V6(address) if address.scope_id() != 0)
        {
            req.extensions_mut()
                .insert(super::cluster_setup::TrustedSetupPeer);
        }
        return next.run(req).await;
    }
    let total = filter.flagged_total.fetch_add(1, Ordering::Relaxed) + 1;
    if super::should_warn(&filter.last_warned, peer) {
        tracing::warn!(
            peer_ip = %peer,
            peer_class = %"outside",
            method = %req.method(),
            path = super::redact_hook_path(req.uri().path()),
            mode = filter.mode.as_str(),
            flagged_total = total,
            "peer filter: request from outside loopback/Tailscale"
        );
    }
    if filter.mode == PeerFilterMode::TailnetOnly {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({"error": "forbidden", "code": "peer_not_allowed"})),
        )
            .into_response();
    }
    next.run(req).await
}
