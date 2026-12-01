//! Browser WebSocket admission uses bounded, expiring, one-use tickets.
//! The shared server token is accepted only in HTTP Authorization headers.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, StatusCode, header};
use sha2::{Digest, Sha256};

const TICKET_TTL: Duration = Duration::from_secs(15);
macro_rules! __adk_probe_item_12_1 {
    ($__vis0:vis) => {
$__vis0 const MAX_PENDING_TICKETS: usize = 1024;
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_12_1!();
#[cfg(feature = "test-support")]
__adk_probe_item_12_1!(pub);

macro_rules! __adk_probe_item_14_1 {
    ($__vis0:vis) => {
struct Ticket {
    origin: String,
    $__vis0 expires: Instant,
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_14_1!();
#[cfg(feature = "test-support")]
__adk_probe_item_14_1!(pub);

macro_rules! __adk_probe_item_20_1 {
    ($__vis0:vis, $__vis1:vis) => {
#[derive(Clone)]
$__vis0 struct DashboardAccess {
    // Same boot snapshot as REST auth. A token change requires the existing
    // server restart, which also invalidates tickets and existing sockets.
    token: Option<Arc<str>>,
    $__vis1 tickets: Arc<Mutex<HashMap<[u8; 32], Ticket>>>,
    browser_guard: Option<super::web_surface::browser_guard::BrowserGuard>,
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_20_1!(pub(crate), );
#[cfg(feature = "test-support")]
__adk_probe_item_20_1!(pub, pub);

macro_rules! __adk_probe_item_28_1 {
    ($__vis0:vis, $__vis1:vis, $__vis2:vis, $__vis3:vis) => {
impl DashboardAccess {
    $__vis0 fn new(config: &crate::config::Config) -> Self {
        Self {
            token: config.server.auth_token.as_deref().map(Arc::from),
            tickets: Arc::default(),
            browser_guard: None,
        }
    }

    /// Same Host allowlist and mode as the HTTP layer, so a socket admitted here
    /// never targets a Host that layer would reject.
    $__vis1 fn with_browser_guard(
        mut self,
        guard: super::web_surface::browser_guard::BrowserGuard,
    ) -> Self {
        self.browser_guard = Some(guard);
        self
    }

    fn request_origin(&self, headers: &HeaderMap) -> Result<String, StatusCode> {
        if self
            .browser_guard
            .as_ref()
            .is_some_and(|guard| guard.rejects_host(headers))
        {
            return Err(StatusCode::FORBIDDEN);
        }
        request_origin(headers)
    }

    $__vis2 fn issue(&self, headers: &HeaderMap) -> Result<(String, u64), StatusCode> {
        let origin = self.request_origin(headers)?;
        let now = Instant::now();
        let mut tickets = self
            .tickets
            .lock()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        tickets.retain(|_, ticket| ticket.expires > now);
        if tickets.len() >= MAX_PENDING_TICKETS {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        let value = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        tickets.insert(
            Sha256::digest(value.as_bytes()).into(),
            Ticket {
                origin,
                expires: now + TICKET_TTL,
            },
        );
        Ok((value, TICKET_TTL.as_secs()))
    }

    $__vis3 fn authorize_ws(&self, headers: &HeaderMap, ticket: Option<&str>) -> bool {
        if let Some(value) = ticket {
            let Ok(origin) = self.request_origin(headers) else {
                return false;
            };
            let Ok(mut tickets) = self.tickets.lock() else {
                return false;
            };
            let key: [u8; 32] = Sha256::digest(value.as_bytes()).into();
            return tickets
                .remove(&key)
                .is_some_and(|entry| entry.origin == origin && entry.expires > Instant::now());
        }
        // Native clients may supply Bearer on their upgrade. A browser without
        // a ticket cannot supply it, and cross-origin browser upgrades are denied.
        if headers.contains_key(header::ORIGIN) && self.request_origin(headers).is_err() {
            return false;
        }
        ws_token_authorized(
            self.token.as_deref(),
            super::routes::auth::extract_bearer(headers).unwrap_or(""),
        )
    }
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_28_1!(pub(crate), pub(super), pub(crate), pub(crate));
#[cfg(feature = "test-support")]
__adk_probe_item_28_1!(pub, pub, pub, pub);

pub(super) fn ws_token_authorized(expected: Option<&str>, supplied: &str) -> bool {
    match expected {
        Some(expected) if !expected.is_empty() => {
            crate::utils::auth::constant_time_token_eq(expected, supplied)
        }
        _ => true,
    }
}

// Pin tickets to the actual request Host and full Origin (scheme + port too).
// Forwarded headers are not trusted. A TLS proxy must preserve the public Host.
fn request_origin(headers: &HeaderMap) -> Result<String, StatusCode> {
    let invalid = StatusCode::FORBIDDEN;
    let raw = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .ok_or(invalid)?;
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .ok_or(invalid)?;
    let origin = url::Url::parse(raw).map_err(|_| invalid)?;
    if !matches!(origin.scheme(), "http" | "https")
        || !origin.username().is_empty()
        || origin.password().is_some()
        || origin.path() != "/"
        || origin.query().is_some()
        || origin.fragment().is_some()
    {
        return Err(invalid);
    }
    let target = url::Url::parse(&format!("{}://{host}", origin.scheme())).map_err(|_| invalid)?;
    if target.origin() != origin.origin()
        || !target.username().is_empty()
        || target.password().is_some()
        || target.path() != "/"
        || target.query().is_some()
        || target.fragment().is_some()
    {
        return Err(invalid);
    }
    Ok(origin.origin().ascii_serialization())
}

#[cfg(test)]
mod tests;
