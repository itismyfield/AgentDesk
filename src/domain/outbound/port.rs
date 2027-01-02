use futures::future::BoxFuture;

use super::intent::OutboundIntent;
use super::result::DeliveryResult;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DispatchMessagePostErrorKind {
    MessageTooLong,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DispatchMessagePostError {
    kind: DispatchMessagePostErrorKind,
    detail: String,
    http_status: Option<reqwest::StatusCode>,
    platform_error_code: Option<i64>,
    unsent: bool,
}

pub fn rejected_status(status: u16) -> bool {
    matches!(status, 400 | 401 | 403 | 404 | 405 | 413 | 422 | 429)
}

impl DispatchMessagePostError {
    pub fn new(kind: DispatchMessagePostErrorKind, detail: String) -> Self {
        Self {
            kind,
            detail,
            http_status: None,
            platform_error_code: None,
            unsent: false,
        }
    }

    pub fn with_unsent(mut self, unsent: bool) -> Self {
        self.unsent = unsent;
        self
    }

    pub fn http(
        kind: DispatchMessagePostErrorKind,
        status: reqwest::StatusCode,
        platform_error_code: Option<i64>,
        detail: String,
    ) -> Self {
        Self {
            kind,
            detail,
            http_status: Some(status),
            platform_error_code,
            unsent: rejected_status(status.as_u16()),
        }
    }

    pub fn kind(&self) -> DispatchMessagePostErrorKind {
        self.kind
    }

    pub fn http_status(&self) -> Option<reqwest::StatusCode> {
        self.http_status
    }

    pub fn platform_error_code(&self) -> Option<i64> {
        self.platform_error_code
    }

    pub fn unsent(&self) -> bool {
        self.unsent
    }

    pub fn is_length_error(&self) -> bool {
        self.kind == DispatchMessagePostErrorKind::MessageTooLong
    }

    pub fn is_transient(&self) -> bool {
        if self.is_length_error() {
            return false;
        }
        self.http_status.is_none_or(|status| {
            status.is_server_error()
                || status == reqwest::StatusCode::TOO_MANY_REQUESTS
                || status == reqwest::StatusCode::REQUEST_TIMEOUT
        })
    }
}

impl std::fmt::Display for DispatchMessagePostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for DispatchMessagePostError {}

pub trait OutboundDelivery: Send + Sync {
    fn deliver(&self, intent: OutboundIntent) -> BoxFuture<'_, DeliveryResult>;
}
