use std::cell::RefCell;

use sqlx::PgPool;

use super::{load, start_log_read};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLookup, HostedOwner, HostedRecord, HostedState,
};
use crate::domain::retry_wait::RetryCause as Cause;
use crate::services::claude_tui::busy_inject::Screen;

pub enum Probe {
    Observed(Screen),
    Unstarted(PgPool),
}

impl Probe {
    pub fn screen(&self) -> Screen {
        match self {
            Self::Observed(screen) => *screen,
            Self::Unstarted(_) => Screen::Unknown,
        }
    }
}

pub type CauseRead = Box<dyn FnMut(fn(&HostedExecution) -> Option<bool>) -> Probe + Send>;

pub type RetryObservation = (Cause, CauseRead);

thread_local! {
    static LEFT: RefCell<Option<RetryObservation>> = const { RefCell::new(None) };
}

pub struct StartWait<'a> {
    at: (&'a PgPool, &'a HostedOwner, u64),
    session: &'a str,
    nonce: &'a str,
    deadline: tokio::time::Instant,
}

impl<'a> StartWait<'a> {
    pub fn new(at: (&'a PgPool, &'a HostedOwner, u64), session: &'a str, nonce: &'a str) -> Self {
        Self {
            at,
            session,
            nonce,
            deadline: tokio::time::Instant::now() + super::SESSION_START_WAIT,
        }
    }

    pub fn remaining(
        &self,
        cancel: Option<&super::CancelToken>,
        working_dir: &str,
    ) -> Result<std::time::Duration, String> {
        let left = self
            .deadline
            .saturating_duration_since(tokio::time::Instant::now());
        super::check_session_start_wait(cancel, left, || {
            self.timed_out(&format!(
                "hosted turn: Claude sent no SessionStart in {working_dir}. Open Claude in that folder, finish its sign-in, folder trust or first-run window, then retry."
            ))
        })?;
        Ok(left)
    }

    pub(super) fn timed_out(&self, detail: &str) -> String {
        let cause = Cause::OwnLaunchTimeout {
            nonce: self.nonce.to_owned(),
        };
        refused(self.at, Some(self.session), cause, detail)
    }
}

pub(crate) fn refused(
    (pool, owner, channel): (&PgPool, &HostedOwner, u64),
    session: Option<&str>,
    cause: Cause,
    detail: &str,
) -> String {
    let wire = cause.refusal(detail);
    let read = read(
        pool.clone(),
        owner.clone(),
        channel,
        session.map(str::to_owned),
        cause.clone(),
    );
    LEFT.with(|left| *left.borrow_mut() = Some((cause, read)));
    wire
}

pub fn take() -> Option<RetryObservation> {
    LEFT.with(|left| left.borrow_mut().take())
}

pub fn read(
    pool: PgPool,
    owner: HostedOwner,
    channel: u64,
    session: Option<String>,
    cause: Cause,
) -> CauseRead {
    use Probe::Observed;
    let mut waiting = false;
    Box::new(move |blocked| {
        let Some(nonce) = cause.nonce() else {
            return Observed(Screen::Gone);
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return Observed(Screen::Unknown);
        };
        let record = match runtime.block_on(load(&pool, &owner)) {
            HostedLookup::Found(found) => found.record,
            HostedLookup::Missing => return Observed(Screen::Ready),
            _ => return Observed(Screen::Unknown),
        };
        let record = match record {
            HostedRecord::Known(record) => record,
            HostedRecord::Legacy => return Observed(Screen::Ready),
            HostedRecord::Unknown(_) => return Observed(Screen::Unknown),
        };
        if record.execution_nonce != nonce || record.state == HostedState::Retired {
            return Observed(Screen::Ready);
        }
        match cause {
            Cause::PendingUnplaced { .. } => return Observed(Screen::Unknown),
            _ if record.state == HostedState::Bound => return Observed(Screen::Ready),
            Cause::PendingUnproven { .. } if record.expected.is_none() => {
                return Observed(Screen::Unknown);
            }
            Cause::PendingUnproven { .. } => return Observed(Screen::Ready),
            _ => {}
        }
        let live = blocked(&record);
        if live == Some(true) {
            waiting = true;
            return Observed(Screen::Blocked);
        }
        let Some(session) = session.as_deref().filter(|_| !waiting) else {
            return Observed(Screen::Ready);
        };
        match start_log_read(channel, &owner.logical_key, nonce, session) {
            Ok(true) => Observed(Screen::Ready),
            Ok(false)
                if live == Some(false)
                    && matches!(
                        cause,
                        Cause::OwnLaunchTimeout { .. } | Cause::PendingUnstarted { .. }
                    ) =>
            {
                Probe::Unstarted(pool.clone())
            }
            _ => Observed(Screen::Unknown),
        }
    })
}
