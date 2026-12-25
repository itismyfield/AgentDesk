use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct ClusterNodeConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trusted_forward_origin: Option<String>,
    pub allow_private_forwarding: bool,
    pub allow_insecure_http_forwarding: bool,
}
