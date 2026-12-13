use axum::extract::{OriginalUri, Request};
use axum::http::Method;
use std::net::{IpAddr, SocketAddr};

// These ranges assume direct tailnet transport; request headers cannot establish membership.
pub(in crate::server::routes) fn is_tailnet_peer(peer: Option<SocketAddr>) -> bool {
    let Some(peer) = peer else {
        return false;
    };
    if matches!(peer, SocketAddr::V6(address) if address.scope_id() != 0) {
        return false;
    }
    match peer.ip().to_canonical() {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            a == 100 && (64..=127).contains(&b)
        }
        IpAddr::V6(ip) => ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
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

#[cfg(test)]
#[test]
fn readiness_requires_exact_post_on_both_paths() {
    let peer = Some("100.64.0.7:42000".parse().unwrap());
    let path = "/internal/node-probe/readiness";
    let neighbor = "/internal/node-probe/readiness/other";
    for (method, relative, original, expected) in [
        (Method::POST, path, path, true),
        (Method::GET, path, path, false),
        (Method::PUT, path, path, false),
        (Method::POST, neighbor, neighbor, false),
        (Method::POST, path, neighbor, false),
        (Method::POST, neighbor, path, false),
    ] {
        let mut req = Request::builder()
            .method(method)
            .uri(relative)
            .body(axum::body::Body::empty())
            .unwrap();
        req.extensions_mut()
            .insert(OriginalUri(format!("/api{original}").parse().unwrap()));
        assert_eq!(allows(&req, peer), expected);
    }
}
