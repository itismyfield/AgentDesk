use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::domain::pipeline::Refusal;

pub type Result<T, E = ProjectError> = std::result::Result<T, E>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Cause {
    Invalid,
    Conflict,
    Missing,
    Database,
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct ProjectError {
    pub cause: Cause,
    pub message: String,
    pub context: Map<String, Value>,
}

impl ProjectError {
    fn new(cause: Cause, message: impl Into<String>) -> Self {
        Self {
            cause,
            message: message.into(),
            context: Map::new(),
        }
    }

    pub fn with_context(mut self, key: &str, value: impl Serialize) -> Self {
        self.context.insert(key.to_owned(), json!(value));
        self
    }
}

impl From<sqlx::Error> for ProjectError {
    fn from(error: sqlx::Error) -> Self {
        let broken = error.as_database_error();
        if let Some(broken) = broken.filter(|broken| broken.is_unique_violation()) {
            let index = broken.constraint().unwrap_or_default().to_owned();
            return conflict("already_exists", "같은 값이 이미 있습니다.")
                .with_context("index", index);
        }
        tracing::error!(%error, "project store failed");
        Self::new(Cause::Database, "project store failed")
    }
}

impl From<Refusal> for ProjectError {
    fn from(refusal: Refusal) -> Self {
        invalid(refusal.code, refusal.detail)
    }
}

pub fn invalid(reason: &str, message: impl Into<String>) -> ProjectError {
    ProjectError::new(Cause::Invalid, message).with_context("reason", reason)
}

pub fn conflict(reason: &str, message: impl Into<String>) -> ProjectError {
    ProjectError::new(Cause::Conflict, message).with_context("reason", reason)
}

pub fn missing(what: &str, id: impl std::fmt::Display) -> ProjectError {
    ProjectError::new(Cause::Missing, format!("{what} {id} 없음"))
        .with_context("reason", format!("{what}_missing"))
}
