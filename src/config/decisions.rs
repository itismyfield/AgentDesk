use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct DecisionsConfig {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub root_forums_by_guild: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub quiet_forums_by_category: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub workspace_by_channel: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub quiet_categories: Vec<String>,
}

impl DecisionsConfig {
    pub fn forum_ids(&self) -> impl Iterator<Item = &String> {
        self.root_forums_by_guild
            .values()
            .chain(self.quiet_forums_by_category.values())
    }

    pub fn is_quiet(&self, category: u64) -> bool {
        self.quiet_categories
            .iter()
            .any(|raw| raw.parse::<u64>() == Ok(category))
    }
}
