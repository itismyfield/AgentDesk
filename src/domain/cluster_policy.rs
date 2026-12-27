use serde::{Deserialize, Serialize};
use serde_json::Value;

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AgentExecutionNode {
    pub default_node_id: Option<String>,
}

impl AgentExecutionNode {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.default_node_id.as_ref().is_some_and(|id| {
            id.is_empty()
                || id.len() > 128
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        }) {
            return Err("default_node_id must be null or a valid node instance ID");
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct ExecutionRequirements {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub os: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub arch: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub repositories: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub backends: Vec<String>,
}

impl ExecutionRequirements {
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    pub fn parse(value: Value) -> Result<Self, String> {
        let policy: Self = serde_json::from_value(value)
            .map_err(|e| format!("invalid execution requirements: {e}"))?;
        for values in [
            &policy.os,
            &policy.arch,
            &policy.nodes,
            &policy.tools,
            &policy.repositories,
            &policy.backends,
        ] {
            if values.len() > 32
                || values.iter().any(|v| {
                    v.is_empty()
                        || v.len() > 128
                        || v.trim() != v
                        || v.chars().any(char::is_control)
                })
            {
                return Err(
                    "execution requirements contain too many, empty or invalid identifiers".into(),
                );
            }
        }
        if policy
            .os
            .iter()
            .any(|v| !["windows", "linux", "macos"].contains(&v.as_str()))
            || policy
                .arch
                .iter()
                .any(|v| !["x86_64", "aarch64"].contains(&v.as_str()))
            || policy
                .backends
                .iter()
                .any(|v| !["process", "tmux"].contains(&v.as_str()))
        {
            return Err("unsupported execution OS, architecture or backend".into());
        }
        if policy.nodes.iter().chain(&policy.tools).any(|v| {
            !v.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        }) {
            return Err("node/tool requirements must be simple identifiers".into());
        }
        if policy.repositories.iter().any(|v| {
            let parts: Vec<_> = v.split('/').collect();
            parts.len() != 2
                || parts.iter().any(|p| {
                    p.is_empty()
                        || *p == "."
                        || *p == ".."
                        || !p
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
                })
        }) {
            return Err("repository requirements must use logical owner/repository IDs".into());
        }
        Ok(policy)
    }
}

pub const ATTACHMENT_CAPABILITY: &str = "attachment_bundle_v1";

pub fn supports_attachment_transfer(node: &serde_json::Value) -> bool {
    node.pointer("/capabilities/intake_worker/features")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|features| {
            features
                .iter()
                .any(|feature| feature == ATTACHMENT_CAPABILITY)
        })
}
