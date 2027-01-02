use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct DecisionsConfig {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub forums_by_category: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub quiet_categories: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocking_imessage: Option<BlockingImessage>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct BlockingImessage {
    pub script: std::path::PathBuf,
    pub people_by_user_id: BTreeMap<String, String>,
}
