use axum::http::HeaderMap;

pub const LOG_TARGET: &str = "agentdesk::api_caller_observability";

enum_labels!(
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum AuthStrength {
        None => "None",
        Loopback => "Loopback",
        TailnetPeer => "TailnetPeer",
        ServerAdmin => "ServerAdmin",
    }
    pub fn as_str(self) -> &'static str
);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestPrincipal {
    pub auth_strength: AuthStrength,
    pub claimed_agent_id: Option<String>,
    pub claimed_channel_id: Option<String>,
}

impl RequestPrincipal {
    pub fn from_headers(headers: &HeaderMap, auth_strength: AuthStrength) -> Self {
        Self {
            auth_strength,
            claimed_agent_id: trimmed_header_value(headers, "x-agent-id"),
            claimed_channel_id: trimmed_header_value(headers, "x-channel-id"),
        }
    }
}

fn trimmed_header_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderMap, HeaderValue};

    #[test]
    fn request_principal_classifies_loopback_bearer_and_none() {
        let mut headers = HeaderMap::new();
        headers.insert("x-agent-id", HeaderValue::from_static("codex"));
        headers.insert("x-channel-id", HeaderValue::from_static("channel-1"));
        headers.insert("authorization", HeaderValue::from_static("Bearer secret"));

        let loopback = RequestPrincipal::from_headers(&headers, AuthStrength::Loopback);
        assert_eq!(loopback.auth_strength, AuthStrength::Loopback);
        assert_eq!(loopback.claimed_agent_id.as_deref(), Some("codex"));
        assert_eq!(loopback.claimed_channel_id.as_deref(), Some("channel-1"));

        let bearer = RequestPrincipal::from_headers(&headers, AuthStrength::ServerAdmin);
        assert_eq!(bearer.auth_strength, AuthStrength::ServerAdmin);

        let none = RequestPrincipal::from_headers(&headers, AuthStrength::None);
        assert_eq!(none.auth_strength, AuthStrength::None);

        let tailnet = RequestPrincipal::from_headers(&headers, AuthStrength::TailnetPeer);
        assert_eq!(tailnet.auth_strength.as_str(), "TailnetPeer");
        assert_eq!(tailnet.claimed_agent_id.as_deref(), Some("codex"));
        assert_eq!(tailnet.claimed_channel_id.as_deref(), Some("channel-1"));
    }
}
