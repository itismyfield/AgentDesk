use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct ClusterNodeConfig {
    /// Operator-owned exact origin used for authenticated session forwarding to
    /// this node. Registry advertisements must match this value; they never
    /// become a fallback trust root when it is absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trusted_forward_origin: Option<String>,
    /// Permit RFC1918, unique-local, or Tailscale CGNAT addresses for this
    /// operator-configured origin. Loopback, link-local, multicast, unspecified,
    /// and metadata addresses remain prohibited.
    #[serde(default)]
    pub allow_private_forwarding: bool,
    /// Permit cleartext HTTP only when every validated target address belongs to
    /// an explicitly allowed private forwarding range. This is independent from
    /// private-address consent and therefore requires both flags.
    #[serde(default)]
    pub allow_insecure_http_forwarding: bool,
}
