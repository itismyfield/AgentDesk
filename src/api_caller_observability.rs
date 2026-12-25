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
    pub fn audit_caller(
        principal: Option<&Self>,
        headers: &HeaderMap,
    ) -> crate::services::session_forwarding::AuditCaller {
        crate::services::session_forwarding::AuditCaller::from_request(
            principal.is_some_and(|p| p.auth_strength == AuthStrength::ServerAdmin),
            headers,
        )
    }

    pub fn claimed_caller(self) -> Option<String> {
        self.claimed_agent_id.or(self.claimed_channel_id)
    }

    pub fn from_headers(headers: &HeaderMap, auth_strength: AuthStrength) -> Self {
        Self {
            auth_strength,
            claimed_agent_id: trimmed_header_value(headers, "x-agent-id"),
            claimed_channel_id: trimmed_header_value(headers, "x-channel-id"),
        }
    }
}

pub fn unverified_actor(claimed: Option<&str>) -> String {
    claimed.map_or_else(
        || "api:unauthenticated".into(),
        |name| format!("api:unverified:{}", name.escape_debug()),
    )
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
    fn forwarded_audits_require_both_origin_and_transport_proof() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-agentdesk-forwarded-by",
            HeaderValue::from_static("leader"),
        );
        for (wire, transport, expected) in [
            ("0", AuthStrength::ServerAdmin, "api:unauthenticated"),
            ("1", AuthStrength::ServerAdmin, "api:server-admin"),
            ("1", AuthStrength::Loopback, "api:unauthenticated"),
            ("1", AuthStrength::None, "api:unauthenticated"),
        ] {
            headers.insert(
                "x-agentdesk-origin-server-admin",
                HeaderValue::from_static(wire),
            );
            let principal = RequestPrincipal::from_headers(&headers, transport);
            let caller = RequestPrincipal::audit_caller(Some(&principal), &headers);
            assert_eq!(caller.actor(&mut serde_json::json!({})), expected);
        }
    }

    #[test]
    fn unauthenticated_audits_name_each_claimed_caller_as_unverified() {
        use crate::services::session_forwarding::AuditCaller;
        let actor = |caller: &AuditCaller| caller.actor(&mut serde_json::json!({}));
        for (agent, channel, expected) in [
            (Some("coord"), Some("42"), "api:unverified:coord"),
            (
                Some("routine-runner"),
                None,
                "api:unverified:routine-runner",
            ),
            (None, Some("42"), "api:unverified:42"),
            (Some("server-admin"), None, "api:unverified:server-admin"),
            (None, None, "api:unauthenticated"),
        ] {
            let mut headers = HeaderMap::new();
            for (name, claim) in [("x-agent-id", agent), ("x-channel-id", channel)] {
                if let Some(claim) = claim {
                    headers.insert(name, HeaderValue::from_static(claim));
                }
            }
            let caller = |headers: &HeaderMap, strength| {
                let principal = RequestPrincipal::from_headers(headers, strength);
                RequestPrincipal::audit_caller(Some(&principal), headers)
            };
            let local = caller(&headers, AuthStrength::None);
            assert_eq!(actor(&local), expected);
            let admin = caller(&headers, AuthStrength::ServerAdmin);
            assert_eq!(actor(&admin), "api:server-admin");

            let request = reqwest::Client::new()
                .post("http://127.0.0.1/")
                .header("x-agentdesk-forwarded-by", "leader");
            let forwarded = local.forward(request).build().unwrap();
            let received = caller(forwarded.headers(), AuthStrength::ServerAdmin);
            assert_eq!(actor(&received), expected);
        }
    }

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
