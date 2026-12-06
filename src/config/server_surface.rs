//! `server` surface settings that live outside the giant `config.rs`.
use serde::{Deserialize, Serialize};

use super::{PeerFilterMode, compiled_defaults};

#[derive(Clone, Deserialize, Serialize, PartialEq)]
pub struct ServerConfig {
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default = "default_host")]
    pub host: String,
    // Issue #2047 Finding 6 — never echo the bearer token via Serialize or Debug.
    // The struct is reachable through many tracing call sites and JSON dumps, so
    // the secret is stripped on the wire and replaced with `<redacted>` in Debug.
    #[serde(default, skip_serializing)]
    pub auth_token: Option<String>,
    /// Issue #3870 — opt-in escape hatch for binding the unauthenticated
    /// control-plane to a non-loopback interface. When `host` is non-loopback
    /// (e.g. `0.0.0.0`) and `auth_token` is unset, startup force-binds to
    /// loopback unless this is `true`. Operators who genuinely want LAN
    /// exposure without a token must set this explicitly (and accept the risk);
    /// the recommended path is to set `auth_token` instead.
    #[serde(default)]
    pub allow_insecure_nonloopback_bind: bool,
    /// Socket-peer source filter for every HTTP route (see `web_surface::peer_filter`).
    #[serde(default, skip_serializing_if = "PeerFilterMode::is_default")]
    pub peer_filter: PeerFilterMode,
    /// Host/Origin/body-type guard for browser-borne requests (see `web_surface::browser_guard`).
    #[serde(default, skip_serializing_if = "BrowserGuardMode::is_default")]
    pub browser_guard: BrowserGuardMode,
}

fn default_port() -> u16 {
    compiled_defaults::load().port
}
fn default_host() -> String {
    compiled_defaults::load().host
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            port: default_port(),
            host: default_host(),
            auth_token: None,
            allow_insecure_nonloopback_bind: false,
            peer_filter: PeerFilterMode::default(),
            browser_guard: BrowserGuardMode::default(),
        }
    }
}

impl ServerConfig {
    /// Loopback address from `defaults.json` (e.g. "127.0.0.1").
    /// Used for self-referencing HTTP requests.
    pub fn loopback() -> String {
        compiled_defaults::load().loopback
    }

    /// Build a base URL for self-referencing API calls: `http://{loopback}:{port}`.
    pub fn local_base_url(&self) -> String {
        ["http://", &Self::loopback(), ":", &self.port.to_string()].concat()
    }
}

/// `server.browser_guard`: what happens to a request that fails the Host
/// allowlist, the cross-site rule, or the JSON body type rule.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserGuardMode {
    /// Serve it unchanged and log one WARN line.
    Log,
    /// Reject it (403, or 415 for the body type rule).
    #[default]
    Enforce,
}

impl BrowserGuardMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Log => "log",
            Self::Enforce => "enforce",
        }
    }

    /// Keeps the default out of saved YAML so a later default change still applies.
    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

impl std::fmt::Debug for ServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerConfig")
            .field("port", &self.port)
            .field("host", &self.host)
            .field(
                "auth_token",
                &self.auth_token.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "allow_insecure_nonloopback_bind",
                &self.allow_insecure_nonloopback_bind,
            )
            .field("peer_filter", &self.peer_filter)
            .field("browser_guard", &self.browser_guard)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::BrowserGuardMode;
    use crate::config::Config;

    #[test]
    fn browser_guard_defaults_to_enforce_and_saved_config_keeps_an_explicit_log() {
        let default_yaml = serde_yaml::to_string(&Config::default()).unwrap();
        assert!(!default_yaml.contains("browser_guard"), "{default_yaml}");
        let default_saved: Config = serde_yaml::from_str(&default_yaml).unwrap();
        assert_eq!(
            default_saved.server.browser_guard,
            BrowserGuardMode::Enforce
        );
        let missing: Config = serde_yaml::from_str("server:\n  port: 8791\n").unwrap();
        assert_eq!(missing.server.browser_guard, BrowserGuardMode::Enforce);

        let parsed: Config = serde_yaml::from_str("server:\n  browser_guard: log\n").unwrap();
        assert_eq!(parsed.server.browser_guard, BrowserGuardMode::Log);
        let saved = serde_yaml::to_string(&parsed).unwrap();
        assert!(saved.contains("browser_guard: log"), "{saved}");
        let reparsed: Config = serde_yaml::from_str(&saved).unwrap();
        assert_eq!(reparsed.server.browser_guard, BrowserGuardMode::Log);
        let explicit: Config = serde_yaml::from_str("server:\n  browser_guard: enforce\n").unwrap();
        assert_eq!(explicit.server.browser_guard, BrowserGuardMode::Enforce);
        assert!(
            !serde_yaml::to_string(&explicit)
                .unwrap()
                .contains("browser_guard")
        );
        assert!(serde_yaml::from_str::<Config>("server:\n  browser_guard: off\n").is_err());
    }

    #[test]
    fn debug_still_redacts_the_token() {
        let mut config = Config::default();
        config.server.auth_token = Some("secret-token-value".into());
        let rendered = format!("{:?}", config.server);
        assert!(!rendered.contains("secret-token-value"), "{rendered}");
        assert!(rendered.contains("<redacted>"), "{rendered}");
        assert!(rendered.contains("browser_guard: Enforce"), "{rendered}");

        let yaml = serde_yaml::to_string(&config.server).unwrap();
        assert!(!yaml.contains("auth_token"), "{yaml}");
        assert!(!yaml.contains("secret-token-value"), "{yaml}");
    }
}
