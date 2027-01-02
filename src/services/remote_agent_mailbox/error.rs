#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("invalid remote agent input")]
    InvalidInput,
    #[error("remote agent request is not accessible")]
    Denied,
    #[error("remote agent question contains a credential")]
    Secret,
    #[error("another question to the remote agent is still open")]
    Busy,
    #[error("remote agent request expired")]
    Expired,
    #[error("remote agent request conflicts with the existing record")]
    Conflict,
    #[error("remote agent storage unavailable")]
    Storage,
}

impl From<sqlx::Error> for Error {
    fn from(_: sqlx::Error) -> Self {
        Self::Storage
    }
}

impl From<crate::services::message_outbox::OutboxEnqueueError> for Error {
    fn from(_: crate::services::message_outbox::OutboxEnqueueError) -> Self {
        Self::Storage
    }
}
