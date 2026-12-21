use std::fmt;

use super::{normalized_reason_code, normalized_session_key};

#[derive(Debug)]
pub enum OutboxEnqueueError {
    SourceNotAllowed { source: String },
    Database(sqlx::Error),
}

impl fmt::Display for OutboxEnqueueError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SourceNotAllowed { source } => write!(
                formatter,
                "message_outbox source `{source}` is not registered for LoopbackInternal"
            ),
            Self::Database(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for OutboxEnqueueError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::SourceNotAllowed { .. } => None,
            Self::Database(error) => Some(error),
        }
    }
}

pub(super) fn enqueue_failed(
    target: &str,
    sender: Option<(&str, &str)>,
    session_key: Option<&str>,
    reason_code: Option<&str>,
    error: &dyn fmt::Display,
) {
    let session_key = normalized_session_key(target, session_key);
    tracing::warn!(
        backend = "postgres",
        target,
        bot = sender.map(|sender| sender.0),
        source = sender.map(|sender| sender.1),
        reason_code = normalized_reason_code(reason_code),
        session_key = session_key.as_deref(),
        "failed to enqueue outbox message: {error}"
    );
}
