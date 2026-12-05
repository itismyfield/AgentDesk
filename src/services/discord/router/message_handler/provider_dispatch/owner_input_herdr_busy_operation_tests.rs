use super::*;
use crate::services::discord::inflight::InflightTurnState;

pub(in super::super::super) fn live_source(
    provider: ProviderKind,
    host: &TurnHost,
    session: &str,
    row: &InflightTurnState,
) -> Option<(String, Option<String>)> {
    super::super::busy_source::live_source(provider, host, session, row)
}

pub(in super::super::super) struct ObservedRegistration {
    pub(in super::super::super) phase: target::Phase,
    pub(in super::super::super) transcript: PathBuf,
    pub(in super::super::super) attempt: Value,
}

impl ObservedRegistration {
    pub(in super::super::super) fn observed(
        mailbox: ChannelMailboxHandle,
        kind: (&str, InputOrigin, bool),
        at: (&TurnHost, &str, Option<(&str, Option<&str>)>),
        original: &PendingQueueItem,
        until_done: Option<UntilDone>,
    ) -> Result<Self, String> {
        let registration = Registration::observed(mailbox, kind, at, original, until_done)?;
        Ok(Self {
            phase: registration.phase,
            transcript: registration.transcript,
            attempt: registration.attempt,
        })
    }
}
