use crate::services::chat::Error;
use crate::services::chat::a2ui::SurfaceError;
use serde_json::Value;

#[cfg(unix)]
pub(crate) mod accept;
#[cfg(unix)]
pub(crate) mod deliver;
#[cfg(unix)]
pub(crate) mod prompt;
#[cfg(unix)]
pub(crate) mod record;

#[derive(Debug, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Input {
    Button,
    Choice {
        values: Vec<String>,
    },
    Form {
        values: serde_json::Map<String, Value>,
    },
}

pub struct Press<'a> {
    pub card: &'a str,
    pub request: &'a str,
    pub channel: u64,
    pub revision: i64,
    pub component: &'a str,
    pub input: Input,
}

pub enum Refused {
    Unknown,
    Changed,
    Ended,
    Expired,
    Invalid,
    TooLong,
    Unavailable(Error),
}

impl From<Error> for Refused {
    fn from(error: Error) -> Self {
        Self::Unavailable(error)
    }
}

impl From<sqlx::Error> for Refused {
    fn from(error: sqlx::Error) -> Self {
        Self::Unavailable(error.into())
    }
}

impl From<SurfaceError> for Refused {
    fn from(error: SurfaceError) -> Self {
        Self::Unavailable(error.into())
    }
}
