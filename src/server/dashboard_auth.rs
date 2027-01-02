use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, StatusCode, header};
use dashmap::DashMap;
use sha2::{Digest, Sha256};
use tokio::time::{interval, timeout};
use uuid::Uuid;

use super::routes::request_actor::{DashboardState, DeviceUser, device_user};

const TICKET_TTL: Duration = Duration::from_secs(15);
const MAX_PENDING_TICKETS: usize = 1024;
const DEVICE_SOCKETS: usize = 4;
const DEVICE_CHECK: Duration = Duration::from_secs(15);
const DEVICE_CHECK_WAIT: Duration = Duration::from_secs(5);
const DEVICE_UNCONFIRMED: Duration = Duration::from_secs(45);

#[derive(PartialEq)]
enum Holder {
    Browser(String),
    Device(Uuid),
}

struct Ticket {
    holder: Holder,
    expires: Instant,
}

#[derive(Clone)]
pub(crate) struct DashboardAccess {
    token: Option<Arc<str>>,
    tickets: Arc<Mutex<HashMap<[u8; 32], Ticket>>>,
    browser_guard: Option<super::web_surface::browser_guard::BrowserGuard>,
    devices: DashboardState,
    device_sockets: Arc<DashMap<Uuid, usize>>,
    devices_only: bool,
    mobile_access: crate::config::MobileAccess,
}

pub(super) struct DeviceSocket {
    device: DeviceUser,
    devices: DashboardState,
    open: Arc<DashMap<Uuid, usize>>,
}

impl Drop for DeviceSocket {
    fn drop(&mut self) {
        let id = self.device.0;
        self.open.alter(&id, |_, count| count - 1);
        self.open.remove_if(&id, |_, count| *count == 0);
    }
}

impl DeviceSocket {
    pub(super) async fn ended(&self) {
        let mut checks = interval(DEVICE_CHECK);
        let mut confirmed = tokio::time::Instant::now();
        loop {
            let at = checks.tick().await;
            let user = device_user(&self.devices, self.device);
            match timeout(DEVICE_CHECK_WAIT, user).await {
                Ok(Ok(Some(_))) => confirmed = at,
                Ok(Ok(None)) => return,
                _ if at.duration_since(confirmed) >= DEVICE_UNCONFIRMED => return,
                _ => {}
            }
        }
    }
}

impl DashboardAccess {
    pub(crate) fn new(config: &crate::config::Config) -> Self {
        Self {
            token: config.server.auth_token.as_deref().map(Arc::from),
            tickets: Arc::default(),
            browser_guard: None,
            devices: DashboardState::new(None, None),
            device_sockets: Arc::default(),
            devices_only: false,
            mobile_access: config.mobile.access,
        }
    }

    pub(super) fn device_decisions(&self) -> bool {
        self.mobile_access == crate::config::MobileAccess::Manage
    }

    pub(super) fn with_devices(mut self, devices: DashboardState) -> Self {
        self.devices = devices;
        self
    }

    pub(super) fn devices_only(mut self) -> Self {
        self.devices_only = true;
        self
    }

    pub(super) fn with_browser_guard(
        mut self,
        guard: super::web_surface::browser_guard::BrowserGuard,
    ) -> Self {
        self.browser_guard = Some(guard);
        self
    }

    pub(crate) fn request_origin(&self, headers: &HeaderMap) -> Result<String, StatusCode> {
        if self
            .browser_guard
            .as_ref()
            .is_some_and(|guard| guard.rejects_host(headers))
        {
            return Err(StatusCode::FORBIDDEN);
        }
        request_origin(headers)
    }

    pub(crate) fn issue(&self, headers: &HeaderMap) -> Result<(String, u64), StatusCode> {
        self.ticket_for(Holder::Browser(self.request_origin(headers)?))
    }

    pub(super) fn issue_to_device(&self, device: DeviceUser) -> Result<(String, u64), StatusCode> {
        self.ticket_for(Holder::Device(device.0))
    }

    fn ticket_for(&self, holder: Holder) -> Result<(String, u64), StatusCode> {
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
                holder,
                expires: now + TICKET_TTL,
            },
        );
        Ok((value, TICKET_TTL.as_secs()))
    }

    pub(super) fn device_of(&self, ticket: &str) -> Option<DeviceUser> {
        let key: [u8; 32] = Sha256::digest(ticket.as_bytes()).into();
        let mut tickets = self.tickets.lock().ok()?;
        let Holder::Device(device) = tickets.get(&key)?.holder else {
            return None;
        };
        let fresh = tickets.remove(&key)?.expires > Instant::now();
        fresh.then_some(DeviceUser(device))
    }

    pub(super) async fn device_socket(
        &self,
        device: DeviceUser,
    ) -> Result<DeviceSocket, StatusCode> {
        *self.device_sockets.entry(device.0).or_default() += 1;
        let socket = DeviceSocket {
            device,
            devices: self.devices.clone(),
            open: Arc::clone(&self.device_sockets),
        };
        if self
            .device_sockets
            .get(&device.0)
            .is_some_and(|count| *count > DEVICE_SOCKETS)
        {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        match device_user(&self.devices, device).await {
            Ok(Some(_)) => Ok(socket),
            Ok(None) => Err(StatusCode::UNAUTHORIZED),
            Err(_) => Err(StatusCode::SERVICE_UNAVAILABLE),
        }
    }

    pub(crate) fn authorize_ws(&self, headers: &HeaderMap, ticket: Option<&str>) -> bool {
        if self.devices_only {
            return false;
        }
        if let Some(value) = ticket {
            let Ok(origin) = self.request_origin(headers) else {
                return false;
            };
            let Ok(mut tickets) = self.tickets.lock() else {
                return false;
            };
            let key: [u8; 32] = Sha256::digest(value.as_bytes()).into();
            return tickets.remove(&key).is_some_and(|entry| {
                entry.holder == Holder::Browser(origin) && entry.expires > Instant::now()
            });
        }
        if headers.contains_key(header::ORIGIN) && self.request_origin(headers).is_err() {
            return false;
        }
        ws_token_authorized(
            self.token.as_deref(),
            super::routes::auth::extract_bearer(headers).unwrap_or(""),
        )
    }
}

pub(super) fn ws_token_authorized(expected: Option<&str>, supplied: &str) -> bool {
    match expected {
        Some(expected) if !expected.is_empty() => {
            crate::utils::auth::constant_time_token_eq(expected, supplied)
        }
        _ => true,
    }
}

fn request_origin(headers: &HeaderMap) -> Result<String, StatusCode> {
    let invalid = StatusCode::FORBIDDEN;
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .ok_or(invalid)?;
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .ok_or(invalid)?;
    super::web_surface::host_allowlist::matching_origin(host, origin).ok_or(invalid)
}

#[cfg(test)]
mod tests;
