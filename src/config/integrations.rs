use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct IntegrationsConfig {
    pub google_calendar: Option<GoogleCalendarConfig>,
    pub reminders: Option<RemindersConfig>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct GoogleCalendarConfig {
    pub owner_id: String,
    pub calendar_id: String,
    pub credentials_file: PathBuf,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RemindersConfig {
    pub owner_id: String,
    pub worker_instance_id: String,
    pub bridge_path: PathBuf,
    #[serde(default)]
    pub command_marker_verified: bool,
}
