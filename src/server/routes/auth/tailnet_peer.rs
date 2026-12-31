use crate::cluster_join::is_tailnet_ip;
use axum::extract::{OriginalUri, Request};
use axum::http::Method;
use std::net::SocketAddr;

pub(in crate::server::routes) fn is_tailnet_peer(peer: Option<SocketAddr>) -> bool {
    match peer {
        Some(SocketAddr::V6(address)) if address.scope_id() != 0 => false,
        Some(peer) => is_tailnet_ip(peer.ip()),
        None => false,
    }
}

fn behind_local_proxy(peer: SocketAddr, headers: &axum::http::HeaderMap) -> Option<SocketAddr> {
    let mut sources = headers.get_all("x-forwarded-for").iter();
    let Some(source) = sources.next() else {
        return Some(peer);
    };
    let proxied = peer.ip().to_canonical().is_loopback() && sources.next().is_none();
    let source = source.to_str().ok().filter(|_| proxied)?;
    Some(SocketAddr::new(source.parse().ok()?, 0))
}

pub(in crate::server::routes) async fn from_registered_node(
    caller: crate::services::session_forwarding::ForwardCallerContext,
    peer: SocketAddr,
    headers: &axum::http::HeaderMap,
) -> bool {
    let Some(pool) = caller.pg_pool.as_ref() else {
        return false;
    };
    let Some(peer) = behind_local_proxy(peer, headers) else {
        return false;
    };
    is_tailnet_peer(Some(peer))
        && !headers.contains_key(axum::http::header::ORIGIN)
        && crate::services::session_forwarding::forwarder_is_at(&caller, headers, peer.ip(), pool)
            .await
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
        ("/internal/approved-input", "/api/internal/approved-input")
        | ("/internal/node-probe/readiness", "/api/internal/node-probe/readiness") => {
            req.method() == Method::POST
        }
        _ => false,
    }
}

#[cfg(test)]
#[path = "tailnet_peer_tests.rs"]
mod tests;
