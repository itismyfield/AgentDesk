use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Detail,
    Minimal,
    Off,
}

impl From<bool> for Level {
    fn from(enabled: bool) -> Self {
        if enabled { Self::Detail } else { Self::Off }
    }
}
