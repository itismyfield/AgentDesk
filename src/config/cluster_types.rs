use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct ClusterNodeConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent_dispatches: Option<u32>,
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

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct ClusterBlackoutWindowConfig {
    pub start: String,
    pub end: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct ClusterDispatchRoutingConfig {
    #[serde(
        default = "default_dispatch_routing_constraints",
        skip_serializing_if = "is_default_dispatch_routing_constraints"
    )]
    pub constraints: Vec<String>,
}

impl Default for ClusterDispatchRoutingConfig {
    fn default() -> Self {
        Self {
            constraints: default_dispatch_routing_constraints(),
        }
    }
}

impl ClusterDispatchRoutingConfig {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// The routing constraint that admits every candidate; the default constraint list holds only it.
pub const NOOP_CONSTRAINT_NAME: &str = "noop";

fn default_dispatch_routing_constraints() -> Vec<String> {
    vec![NOOP_CONSTRAINT_NAME.to_string()]
}

fn is_default_dispatch_routing_constraints(values: &[String]) -> bool {
    values == default_dispatch_routing_constraints().as_slice()
}
