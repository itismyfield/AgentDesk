use serde::{Deserialize, Serialize};

use super::{PeerFilterMode, compiled_defaults};

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct ServerConfig {
    pub port: u16,
    pub host: String,
    #[serde(skip_serializing)]
    pub auth_token: Option<String>,
    pub allow_insecure_nonloopback_bind: bool,
    #[serde(skip_serializing_if = "super::agent_channels::is_default")]
    pub peer_filter: PeerFilterMode,
    #[serde(skip_serializing_if = "super::agent_channels::is_default")]
    pub browser_guard: BrowserGuardMode,
}

impl Default for ServerConfig {
    fn default() -> Self {
        let defaults = compiled_defaults::load();
        Self {
            port: defaults.port,
            host: defaults.host,
            auth_token: None,
            allow_insecure_nonloopback_bind: false,
            peer_filter: PeerFilterMode::default(),
            browser_guard: BrowserGuardMode::default(),
        }
    }
}

impl ServerConfig {
    pub fn loopback() -> String {
        compiled_defaults::load().loopback
    }

    pub fn local_base_url(&self) -> String {
        ["http://", &Self::loopback(), ":", &self.port.to_string()].concat()
    }
}

enum_labels!(
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum BrowserGuardMode {
        Log => "log",
        #[default]
        Enforce => "enforce",
    }
    pub fn as_str(self) -> &'static str
);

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
