use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct GitHubConfig {
    #[serde(default)]
    pub repos: Vec<String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub repo_dirs: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub repo_aliases: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agent_routes: BTreeMap<String, Vec<GitHubAgentRoute>>,
    #[serde(default = "default_sync_interval")]
    pub sync_interval_minutes: u64,
}

impl Default for GitHubConfig {
    fn default() -> Self {
        Self {
            repos: Vec::new(),
            repo_dirs: BTreeMap::new(),
            repo_aliases: BTreeMap::new(),
            agent_routes: BTreeMap::new(),
            sync_interval_minutes: default_sync_interval(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct GitHubAgentRoute {
    pub agent_id: String,
    pub signals: Vec<String>,
    pub confidence: u8,
}

impl GitHubConfig {
    pub fn is_repo_slug(value: &str) -> bool {
        let Some((owner, repo)) = value.split_once('/') else {
            return false;
        };
        owner
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
            && owner
                .as_bytes()
                .last()
                .is_some_and(u8::is_ascii_alphanumeric)
            && owner
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !matches!(repo, "" | "." | "..")
            && repo
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    }

    pub fn issue_repo(&self, input: &str) -> Result<String, String> {
        let input = input.trim();
        if input.is_empty() {
            return Err("repo is required".to_owned());
        }
        if input.eq_ignore_ascii_case("ADK") {
            return Ok("itismyfield/AgentDesk".to_owned());
        }
        if Self::is_repo_slug(input) {
            return Ok(input.to_owned());
        }
        let mut aliases = self
            .repo_aliases
            .iter()
            .filter(|(alias, _)| alias.eq_ignore_ascii_case(input));
        if let Some((_, repo)) = aliases.next()
            && aliases.next().is_none()
            && Self::is_repo_slug(repo)
            && self
                .repos
                .iter()
                .any(|known| known.eq_ignore_ascii_case(repo))
        {
            return Ok(repo.to_owned());
        }
        Err("repo must be ADK, a registered alias, or owner/repo".to_owned())
    }

    pub fn agent_routes_for(&self, repo: &str) -> &[GitHubAgentRoute] {
        self.agent_routes
            .get(repo)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }
}

fn default_sync_interval() -> u64 {
    5
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alias_is_not_a_default_and_must_target_a_registered_repository() {
        let mut config = GitHubConfig::default();
        assert!(config.issue_repo("CH").is_err());
        assert_eq!(config.issue_repo("ADK").unwrap(), "itismyfield/AgentDesk");
        config
            .repo_aliases
            .insert("CH".into(), "sample/project".into());
        assert!(config.issue_repo("ch").is_err());
        config.repos.push("Sample/Project".into());
        assert_eq!(config.issue_repo("ch").unwrap(), "sample/project");
        assert_eq!(
            config.issue_repo("direct/project").unwrap(),
            "direct/project"
        );
        config
            .repo_aliases
            .insert("ch".into(), "other/project".into());
        assert!(config.issue_repo("CH").is_err());
    }
}
