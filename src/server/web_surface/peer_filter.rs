//! Source filter on the socket peer address for the whole HTTP surface.
//! Forwarded headers are never consulted; a Tailscale serve proxy arrives as loopback.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::{
    Json, Router,
    extract::{ConnectInfo, Request, State},
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
};

use crate::config::PeerFilterMode;

const WARN_INTERVAL: Duration = Duration::from_secs(60);
// Bounds the per-peer warn throttle; overflow only means extra warn lines.
const MAX_WARNED_PEERS: usize = 1024;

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

    fn should_warn(&self, peer: IpAddr, now: Instant) -> bool {
        let Ok(mut last_warned) = self.last_warned.lock() else {
            return true;
        };
        if last_warned
            .get(&peer)
            .is_some_and(|at| now.duration_since(*at) < WARN_INTERVAL)
        {
            return false;
        }
        if last_warned.len() >= MAX_WARNED_PEERS {
            last_warned.clear();
        }
        last_warned.insert(peer, now);
        true
    }
}

enum_labels!(
    /// Where a socket peer sits relative to the trust boundary.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum PeerClass {
        Loopback => "loopback",
        /// 100.64.0.0/10 or fd7a:115c:a1e0::/48.
        Tailscale => "tailscale",
        /// Everything else, private LAN ranges included.
        Outside => "outside",
    }
    fn as_str(self) -> &'static str
);

/// IPv4-mapped IPv6 is judged as IPv4.
fn classify_peer(ip: IpAddr) -> PeerClass {
    if ip.to_canonical().is_loopback() {
        PeerClass::Loopback
    } else if crate::services::cluster::join::is_tailnet_ip(ip) {
        PeerClass::Tailscale
    } else {
        PeerClass::Outside
    }
}

#[derive(Clone, Copy)]
pub(super) struct TrustedSetupPeer;

async fn filter(State(filter): State<PeerFilter>, mut req: Request, next: Next) -> Response {
    // In-process requests have no socket; the served listener always supplies one.
    let Some(socket) = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0)
    else {
        return next.run(req).await;
    };
    let peer = socket.ip();
    let class = classify_peer(peer);
    if matches!(class, PeerClass::Loopback | PeerClass::Tailscale) {
        if super::cluster_setup_path(req.uri().path())
            && filter.mode == PeerFilterMode::TailnetOnly
            && !matches!(socket, SocketAddr::V6(address) if address.scope_id() != 0)
        {
            req.extensions_mut().insert(TrustedSetupPeer);
        }
        return next.run(req).await;
    }
    let total = filter.flagged_total.fetch_add(1, Ordering::Relaxed) + 1;
    if filter.should_warn(peer, Instant::now()) {
        tracing::warn!(
            peer_ip = %peer,
            peer_class = %class.as_str(),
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
