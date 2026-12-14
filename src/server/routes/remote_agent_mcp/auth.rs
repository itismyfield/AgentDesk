use axum::Json;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::config::remote_agents::{RemoteAgentsConfig, RemotePeer};

pub(super) const READ: &str = "remote_mailbox:read";
pub(super) const REPLY: &str = "remote_mailbox:reply";
pub(super) const SUBSCRIBE: &str = "remote_mailbox:subscribe";
pub(super) const SCOPES: [&str; 3] = [READ, REPLY, SUBSCRIBE];

pub(super) struct Granted {
    pub(super) peer: &'static RemotePeer,
    pub(super) identity: String,
    pub(super) expires_at: DateTime<Utc>,
    scope: String,
}

impl Granted {
    pub(super) fn has(&self, scope: &str) -> bool {
        self.scope
            .split_ascii_whitespace()
            .any(|word| word == scope)
    }
}

#[derive(Deserialize)]
struct Introspection {
    active: bool,
    iss: String,
    sub: String,
    aud: Value,
    exp: i64,
    scope: String,
}

impl Introspection {
    fn peer(self, config: &'static RemoteAgentsConfig, now: i64) -> Option<Granted> {
        let oauth = config.oauth.as_ref()?;
        let audience = self.aud.as_str() == Some(oauth.resource.as_str())
            || self.aud.as_array().is_some_and(|audience| {
                audience
                    .iter()
                    .any(|value| value.as_str() == Some(oauth.resource.as_str()))
            });
        if !self.active || self.iss != oauth.issuer || !audience || self.exp <= now {
            return None;
        }
        let (name, peer) = config
            .peers
            .iter()
            .find(|(_, peer)| peer.subject == self.sub)?;
        Some(Granted {
            peer,
            identity: config.peer_identity(name, peer)?,
            expires_at: DateTime::from_timestamp(self.exp, 0)?,
            scope: self.scope,
        })
    }
}

pub(super) fn challenge(config: &RemoteAgentsConfig, scope: Option<&str>) -> Response {
    let Some(oauth) = config.oauth.as_ref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let directory = oauth
        .resource
        .strip_suffix("/mcp")
        .unwrap_or(&oauth.resource);
    let reason = if scope.is_some() {
        "insufficient_scope"
    } else {
        "invalid_token"
    };
    let value = format!(
        "Bearer resource_metadata=\"{directory}/.well-known/oauth-protected-resource\", scope=\"{}\", error=\"{reason}\"",
        scope.map_or_else(|| SCOPES.join(" "), str::to_owned),
    );
    let status = if scope.is_some() {
        StatusCode::FORBIDDEN
    } else {
        StatusCode::UNAUTHORIZED
    };
    (
        status,
        [
            (header::WWW_AUTHENTICATE, value),
            (header::CACHE_CONTROL, "no-store".into()),
        ],
        Json(json!({"error": reason})),
    )
        .into_response()
}

pub(super) fn bearer(headers: &HeaderMap) -> Option<&str> {
    let (scheme, token) = headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .split_once(' ')?;
    (scheme.eq_ignore_ascii_case("bearer")
        && !token.is_empty()
        && token.len() <= 8_192
        && !token.bytes().any(|byte| byte.is_ascii_whitespace()))
    .then_some(token)
}

pub(super) async fn check(
    token: &str,
    config: &'static RemoteAgentsConfig,
) -> Result<Granted, StatusCode> {
    let unavailable = StatusCode::SERVICE_UNAVAILABLE;
    let oauth = config.oauth.as_ref().ok_or(unavailable)?;
    let secret = std::env::var(&oauth.client_secret_env)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .ok_or(unavailable)?;
    let client = reqwest::Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .map_err(|_| unavailable)?;
    let mut response = client
        .post(&oauth.introspection_url)
        .basic_auth(&oauth.client_id, Some(secret))
        .form(&[("token", token), ("token_type_hint", "access_token")])
        .send()
        .await
        .map_err(|_| unavailable)?;
    if !response.status().is_success() {
        return Err(unavailable);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable)? {
        if bytes.len() + chunk.len() > 16_384 {
            return Err(unavailable);
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice::<Introspection>(&bytes)
        .ok()
        .and_then(|body| body.peer(config, Utc::now().timestamp()))
        .ok_or(StatusCode::UNAUTHORIZED)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn introspection_rejects_wrong_audience_issuer_owner_or_expiry() {
        let config: &'static RemoteAgentsConfig = Box::leak(Box::new(serde_json::from_value(json!({
            "oauth": {
                "resource":"https://mcp.example/api/integrations/remote-agent/mcp","issuer":"https://id.example",
                "introspection_url":"https://id.example/introspect","client_id":"fixture",
                "client_secret_env":"MAILBOX_FIXTURE_SECRET"
            },
            "peers":{"pilot":{"subject":"owner","mailbox_id":"pilot","home_node":"test-node","callback_host":"callback.example"}}
        })).unwrap()));
        let claims = json!({
            "active":true, "iss":"https://id.example", "sub":"owner",
            "aud":["https://mcp.example/api/integrations/remote-agent/mcp"], "exp":1001,
            "scope":"remote_mailbox:read"
        });
        let evaluate = |claims| {
            serde_json::from_value::<Introspection>(claims)
                .unwrap()
                .peer(config, 1000)
        };
        let granted = evaluate(claims.clone()).unwrap();
        assert!(granted.has(READ));
        assert!(!granted.has(REPLY));
        assert!(!granted.has(SUBSCRIBE));
        let tools = super::super::tool_catalog(&granted);
        let visible = tools["tools"].as_array().unwrap();
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0]["name"], "read_remote_request");
        assert_eq!(visible[0]["securitySchemes"][0]["scopes"], json!([READ]));
        for (field, value) in [
            ("active", json!(false)),
            ("iss", json!("https://other.example")),
            ("sub", json!("new-owner")),
            ("aud", json!("other-resource")),
            ("exp", json!(1000)),
        ] {
            let mut other = claims.clone();
            other[field] = value;
            assert!(evaluate(other).is_none(), "{field}");
        }
    }
}
