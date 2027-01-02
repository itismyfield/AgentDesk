use anyhow::ensure;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum MobileAccess {
    #[default]
    None,
    Read,
    Talk,
    Manage,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct MobileConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public_origin: Option<String>,
    pub link_required: bool,
    pub cards: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub listen_port: Option<u16>,
    pub access: MobileAccess,
}

impl MobileConfig {
    pub(super) fn validate(&self, server_port: u16) -> anyhow::Result<()> {
        ensure!(
            !self.cards || self.link_required && self.public_origin.is_some(),
            "mobile.cards needs mobile.public_origin and mobile.link_required"
        );
        ensure!(
            self.listen_port
                .is_none_or(|port| port != 0 && port != server_port),
            "mobile.listen_port must be a port of its own, not server.port"
        );
        ensure!(
            self.listen_port.is_none() || self.public_origin.is_some(),
            "mobile.listen_port needs mobile.public_origin"
        );
        ensure!(
            self.access == MobileAccess::None || self.link_required && self.listen_port.is_some(),
            "mobile.access needs mobile.listen_port and mobile.link_required"
        );
        let Some(origin) = &self.public_origin else {
            return Ok(());
        };
        let parsed = url::Url::parse(origin).ok();
        ensure!(
            parsed.is_some_and(
                |url| url.scheme() == "https" && url.origin().ascii_serialization() == *origin
            ),
            "mobile.public_origin must be an HTTPS origin such as https://mobile.example.com"
        );
        Ok(())
    }
}
