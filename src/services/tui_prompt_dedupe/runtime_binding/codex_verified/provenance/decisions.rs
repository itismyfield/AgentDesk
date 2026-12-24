#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PersistenceReason {
    MissingEvidence,
    IdentityMismatch,
    SourceChanged,
    PrefixChanged,
    ActorUnavailable,
    ActorStale,
    WrongReply,
    StorageFailed,
    ReadBackMismatch,
    Denied,
}

impl PersistenceReason {
    pub(crate) fn from_store(error: &crate::services::tui_o::store::StoreError) -> Self {
        use crate::services::tui_o::store::StoreError;
        match error {
            StoreError::Rejected(_) => Self::IdentityMismatch,
            StoreError::Io(_) | StoreError::Halt(_) | StoreError::SpoolFull => Self::StorageFailed,
        }
    }
}
