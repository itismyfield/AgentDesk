use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

enum_labels!(
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case", try_from = "String")]
    pub enum ClusterRole {
        Hub => "hub",
        Runner => "runner",
        #[default]
        Auto => "auto",
    }
    pub fn as_str(self) -> &'static str
);

impl ClusterRole {
    pub(crate) fn registry_value(self) -> &'static str {
        match self {
            Self::Hub => "leader",
            Self::Runner => "worker",
            Self::Auto => "auto",
        }
    }
}

impl FromStr for ClusterRole {
    type Err = &'static str;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "hub" | "leader" => Ok(Self::Hub),
            "runner" | "worker" => Ok(Self::Runner),
            "auto" => Ok(Self::Auto),
            _ => Err("cluster.role must be hub, runner, or auto (legacy aliases: leader, worker)"),
        }
    }
}

impl TryFrom<String> for ClusterRole {
    type Error = &'static str;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        raw.parse()
    }
}

impl fmt::Display for ClusterRole {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ClusterConfig;

    #[test]
    fn unknown_role_cannot_silently_participate_in_hub_election() {
        for input in ["", "hbu", "runnner", "standby"] {
            assert!(serde_yaml::from_str::<ClusterConfig>(&format!("role: '{input}'")).is_err());
        }
        assert_eq!(ClusterConfig::default().role, ClusterRole::Auto);
    }
}
