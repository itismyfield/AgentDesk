use super::*;
use crate::services::discord::inflight::InflightTurnState;

pub(in super::super::super) struct ObservedRegistration {
    pub(in super::super::super) phase: target::Phase,
    pub(in super::super::super) transcript: PathBuf,
    pub(in super::super::super) attempt: Value,
}

