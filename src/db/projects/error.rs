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
    ReadUnavailable,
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
        let constraint = broken.and_then(|broken| broken.constraint());
        match constraint.unwrap_or_default() {
            "projects_pkey" => {
                return conflict("project_exists", "같은 ID의 프로젝트가 이미 있습니다.");
            }
            "projects_repo_umbrella_issue_key" | "project_items_one_closer" => return taken(),
            "projects_owner_user_id_fkey" => {
                return invalid("owner_not_found", "담당자로 적은 사용자가 없습니다.");
            }
            index if broken.is_some_and(|broken| broken.is_unique_violation()) => {
                return conflict("already_exists", "같은 값이 이미 있습니다.")
                    .with_context("index", index);
            }
            _ => {}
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

pub(super) fn taken() -> ProjectError {
    conflict(
        "issue_in_other_project",
        "이 이슈는 이미 다른 자리에 있습니다.",
    )
}

pub fn missing(what: &str, id: impl std::fmt::Display) -> ProjectError {
    ProjectError::new(Cause::Missing, format!("{what} {id} 없음"))
        .with_context("reason", format!("{what}_not_found"))
}

pub(super) fn read_unavailable(error: sqlx::Error) -> ProjectError {
    tracing::warn!(%error, "dashboard request could not use postgres");
    ProjectError::new(Cause::ReadUnavailable, "database unavailable")
        .with_context("reason", "database_unavailable")
}
