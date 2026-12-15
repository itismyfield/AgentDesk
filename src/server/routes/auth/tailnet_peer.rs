use crate::services::cluster::join::is_tailnet_ip;
use axum::extract::{OriginalUri, Request};
use axum::http::Method;
use std::net::SocketAddr;

// These ranges assume direct tailnet transport; request headers cannot establish membership.
pub(in crate::server::routes) fn is_tailnet_peer(peer: Option<SocketAddr>) -> bool {
    let Some(peer) = peer else {
        return false;
    };
    if matches!(peer, SocketAddr::V6(address) if address.scope_id() != 0) {
        return false;
    }
    is_tailnet_ip(peer.ip())
}

pub(super) fn allows(req: &Request, peer: Option<SocketAddr>) -> bool {
    if !is_tailnet_peer(peer) {
        return false;
    }
    let Some(original) = req.extensions().get::<OriginalUri>() else {
        return false;
    };
    match (req.uri().path(), original.0.path()) {
        ("/internal/node-probe", "/api/internal/node-probe") => req.method() == Method::GET,
        ("/internal/node-probe/readiness", "/api/internal/node-probe/readiness") => {
            req.method() == Method::POST
        }
        ("/internal/home-stop/v1", "/api/internal/home-stop/v1") => req.method() == Method::POST,
        _ => false,
    }
}

#[cfg(test)]
#[path = "tailnet_peer_tests.rs"]
mod tests;
