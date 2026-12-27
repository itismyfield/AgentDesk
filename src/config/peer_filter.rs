use serde::{Deserialize, Serialize};

enum_labels!(
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum PeerFilterMode {
        Off => "off",
        Log => "log",
        #[default]
        #[serde(alias = "enforce")]
        TailnetOnly => "tailnet_only",
    }
    pub fn as_str(self) -> &'static str
);
