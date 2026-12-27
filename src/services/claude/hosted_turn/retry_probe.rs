use std::cell::RefCell;

use sqlx::PgPool;

use super::{HostedTurn, load, start_logged};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedLookup, HostedOwner, HostedRecord, HostedState,
};
use crate::domain::retry_wait::RetryCause as Cause;
use crate::services::claude_tui::busy_inject::Screen;

pub type CauseRead = Box<dyn FnMut() -> Screen + Send>;

pub type RetryObservation = (Cause, CauseRead);

thread_local! {
    static LEFT: RefCell<Option<RetryObservation>> = const { RefCell::new(None) };
}

pub(crate) fn refused(
    turn: &HostedTurn<'_>,
    session_id: &str,
    cause: Cause,
    detail: &str,
) -> String {
    let wire = cause.refusal(detail);
    let read = read(
        turn.pool.clone(),
        turn.owner.clone(),
        turn.channel_id,
        session_id.to_owned(),
        cause.clone(),
    );
    LEFT.with(|left| *left.borrow_mut() = Some((cause, read)));
    wire
}

pub fn take() -> Option<RetryObservation> {
    LEFT.with(|left| left.borrow_mut().take())
}

#[cfg(any(test, feature = "test-support"))]
pub fn read_for_test(
    pool: PgPool,
    owner: HostedOwner,
    channel: u64,
    session: String,
    cause: Cause,
) -> CauseRead {
    read(pool, owner, channel, session, cause)
}

pub(crate) fn read(
    pool: PgPool,
    owner: HostedOwner,
    channel: u64,
    session: String,
    cause: Cause,
) -> CauseRead {
    use crate::services::session_host::hosted_run;
    let mut waiting = false;
    Box::new(move || {
        let Some(nonce) = cause.nonce() else {
            return Screen::Gone;
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return Screen::Unknown;
        };
        let record = match runtime.block_on(load(&pool, &owner)) {
            HostedLookup::Found(found) => found.record,
            HostedLookup::Missing => return Screen::Ready,
            _ => return Screen::Unknown,
        };
        let record = match record {
            HostedRecord::Known(record) => record,
            HostedRecord::Legacy => return Screen::Ready,
            HostedRecord::Unknown(_) => return Screen::Unknown,
        };
        if record.execution_nonce != nonce || record.state == HostedState::Retired {
            return Screen::Ready;
        }
        match cause {
            Cause::PendingUnplaced { .. } => Screen::Unknown,
            _ if record.state == HostedState::Bound => Screen::Ready,
            Cause::PendingUnproven { .. } if record.expected.is_none() => Screen::Unknown,
            Cause::PendingUnproven { .. } => Screen::Ready,
            _ if hosted_run::of(&record)
                .is_some_and(|run| run.alive() && run.asks_approval() == Ok(true)) =>
            {
                waiting = true;
                Screen::Blocked
            }
            _ if waiting || start_logged(channel, &owner.logical_key, nonce, &session) => {
                Screen::Ready
            }
            _ => Screen::Unknown,
        }
    })
}
