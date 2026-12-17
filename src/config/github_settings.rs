use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct GitHubConfig {
    #[serde(default)]
    pub repos: Vec<String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub(crate) repo_dirs: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    repo_aliases: BTreeMap<String, String>,
    #[serde(default = "default_sync_interval")]
    pub sync_interval_minutes: u64,
}

impl Default for GitHubConfig {
    fn default() -> Self {
        Self {
            repos: Vec::new(),
            repo_dirs: BTreeMap::new(),
            repo_aliases: BTreeMap::new(),
            sync_interval_minutes: default_sync_interval(),
        }
    }
}

fn default_sync_interval() -> u64 {
    5
}

impl GitHubConfig {
    pub fn issue_repo(&self, input: &str) -> Result<String, String> {
        let input = input.trim();
        if input.is_empty() {
            return Err("repo is required".to_owned());
        }
        if is_repo_slug(input) {
            return Ok(input.to_owned());
        }
        let mut aliases = self
            .repo_aliases
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case(input));
        if let Some((_, repo)) = aliases.next() {
            if aliases.next().is_none()
                && is_repo_slug(repo)
                && self
                    .repos
                    .iter()
                    .any(|registered| registered.eq_ignore_ascii_case(repo))
            {
                return Ok(repo.to_owned());
            }
            return Err("repo alias must name one configured repository".to_owned());
        }
        if input.eq_ignore_ascii_case("adk") {
            return Ok("itismyfield/AgentDesk".to_owned());
        }
        Err("repo must be ADK, a configured alias, or owner/repo".to_owned())
    }
}

fn is_repo_slug(value: &str) -> bool {
    value.split_once('/').is_some_and(|(owner, name)| {
        !owner.is_empty()
            && owner
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            && !matches!(name, "" | "." | "..")
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    })
}
