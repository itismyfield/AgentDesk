use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct DesktopHandoffConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cua_driver_bin: Option<PathBuf>,
}

impl DesktopHandoffConfig {
    pub(crate) fn is_default(&self) -> bool {
        self.cua_driver_bin.is_none()
    }
}
