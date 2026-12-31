use anyhow::ensure;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct MobileConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public_origin: Option<String>,
    pub link_required: bool,
    pub cards: bool,
}

impl MobileConfig {
    pub(super) fn validate(&self) -> anyhow::Result<()> {
        ensure!(
            !self.cards || self.link_required && self.public_origin.is_some(),
            "mobile.cards needs mobile.public_origin and mobile.link_required"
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
