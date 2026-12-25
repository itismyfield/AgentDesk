use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct KanbanConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_alert_threshold: Option<u32>,
}
