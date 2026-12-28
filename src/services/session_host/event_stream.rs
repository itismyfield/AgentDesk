use std::time::{Duration, Instant};

use super::model::{
    HostError, HostMutation, HostOscEvent, HostRefusal, HostSessionRef, Osc7501Record,
    Osc7501State, SubmitAck,
};
use super::traits::{HostOscEventStream, InteractiveSessionHost};

const BACKOFF: [Duration; 8] = [
    Duration::from_millis(100),
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_secs(15),
];
pub const FIRST_STATUS_WAIT: Duration = Duration::from_secs(15);
const TURN_START_WAIT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(500);

pub(super) trait OscRawConnection: Send {
    fn next_raw(&mut self, deadline: Instant) -> Result<Option<HostOscEvent>, HostError>;
}

pub(super) enum OscConnection {
    Open(Option<Osc7501Record>, Box<dyn OscRawConnection>),
    Gone,
}

pub(super) trait OscRawConnector: Send {
    fn connect(&mut self, deadline: Instant) -> Result<OscConnection, HostError>;
}

pub(super) struct ReconnectingOscStream<C> {
    connector: C,
    connection: Option<Box<dyn OscRawConnection>>,
    reported: Option<Osc7501Record>,
    backoff: Vec<Duration>,
    failures: usize,
    exited: bool,
}

impl<C: OscRawConnector> ReconnectingOscStream<C> {
    pub(super) fn new(connector: C) -> Self {
        Self::with_backoff(connector, BACKOFF.to_vec())
    }

    pub(super) fn with_backoff(connector: C, backoff: Vec<Duration>) -> Self {
        Self {
            connector,
            connection: None,
            reported: None,
            backoff,
            failures: 0,
            exited: false,
        }
    }

    fn exit(&mut self, exit_code: Option<i64>) -> Result<Option<HostOscEvent>, HostError> {
        self.exited = true;
        Ok(Some(HostOscEvent::Exited { exit_code }))
    }

    fn pause(&mut self, broken: HostError, deadline: Instant) -> Result<(), HostError> {
        self.connection = None;
        let Some(pause) = self.backoff.get(self.failures).copied() else {
            return Err(HostError::Transport(format!(
                "osc events lost after {} retries: {broken:?}",
                self.failures
            )));
        };
        let left = deadline.saturating_duration_since(Instant::now());
        std::thread::sleep(pause.min(left));
        if pause > left {
            return Err(HostError::Timeout);
        }
        self.failures += 1;
        Ok(())
    }
}

impl<C: OscRawConnector> HostOscEventStream for ReconnectingOscStream<C> {
    fn next_event(&mut self, deadline: Instant) -> Result<Option<HostOscEvent>, HostError> {
        while !self.exited {
            let Some(connection) = &mut self.connection else {
                match self.connector.connect(deadline) {
                    Ok(OscConnection::Gone) => return self.exit(None),
                    Ok(OscConnection::Open(status, connection)) => {
                        self.connection = Some(connection);
                        if let Some(status) = status
                            && !status.older_than(self.reported.as_ref().and_then(|last| last.turn))
                        {
                            self.reported = Some(status.clone());
                            return Ok(Some(HostOscEvent::Status7501(status)));
                        }
                    }
                    Err(HostError::Timeout) => return Err(HostError::Timeout),
                    Err(broken) => self.pause(broken, deadline)?,
                }
                continue;
            };
            match connection.next_raw(deadline) {
                Ok(Some(HostOscEvent::Exited { exit_code })) => return self.exit(exit_code),
                Ok(Some(HostOscEvent::Status7501(status))) => {
                    self.failures = 0;
                    if !status.older_than(self.reported.as_ref().and_then(|last| last.turn))
                        && self
                            .reported
                            .replace(status.clone())
                            .is_none_or(|last| !last.same_report(&status))
                    {
                        return Ok(Some(HostOscEvent::Status7501(status)));
                    }
                }
                Ok(None) => self.failures = 0,
                Err(HostError::Timeout) => return Err(HostError::Timeout),
                Err(broken) => self.pause(broken, deadline)?,
            }
        }
        Ok(None)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FirstSubmitOutcome {
    Started,
    NotSent(HostRefusal),
    UnconfirmedNotDelivered(String),
    Indeterminate(String),
}

pub struct FirstInput<'a> {
    pub host: &'a dyn InteractiveSessionHost,
    pub session: HostSessionRef<'a>,
    pub cancelled: &'a dyn Fn() -> bool,
    pub recorded: &'a dyn Fn() -> Result<bool, String>,
}

pub(super) struct FirstInputWaits {
    pub ready: Duration,
    pub start: Duration,
}

enum Waited {
    Reported(Option<Osc7501Record>),
    Silent,
    Exited,
    Cancelled,
}

impl FirstInput<'_> {
    pub fn opened(&self) -> bool {
        let first = self.wait(&mut self.events(), FIRST_STATUS_WAIT, |_| true, &|| false);
        matches!(first, Waited::Reported(_) | Waited::Silent)
    }

    pub fn submit(&self, send: impl Fn() -> Result<SubmitAck, HostError>) -> FirstSubmitOutcome {
        self.submit_within(
            FirstInputWaits {
                ready: FIRST_STATUS_WAIT,
                start: TURN_START_WAIT,
            },
            send,
        )
    }

    pub(super) fn submit_within(
        &self,
        waits: FirstInputWaits,
        send: impl Fn() -> Result<SubmitAck, HostError>,
    ) -> FirstSubmitOutcome {
        let started = || (self.recorded)() == Ok(true);
        let mut stream = self.events();
        let mut before = None;
        let mut waited = self.wait(&mut stream, waits.ready, |_| true, &|| false);
        let typeable = Instant::now() + waits.ready;
        let (ack, unclear) = loop {
            match waited {
                Waited::Reported(status) => before = status,
                Waited::Silent if before.is_none() => tracing::warn!(
                    session = self.session.name,
                    "no OSC 7501 before first input"
                ),
                Waited::Silent => {}
                Waited::Exited => return FirstSubmitOutcome::NotSent(HostRefusal::TargetMissing),
                Waited::Cancelled => {
                    return FirstSubmitOutcome::NotSent(HostRefusal::Precondition(
                        "cancelled before the first input".into(),
                    ));
                }
            }
            if (before.as_ref()).is_some_and(|now| now.state == Osc7501State::Blocked) {
                return FirstSubmitOutcome::NotSent(HostRefusal::NotReady("blocked".into()));
            }
            let ack = match send() {
                Ok(ack) => ack,
                Err(error) => {
                    return FirstSubmitOutcome::NotSent(HostRefusal::Precondition(format!(
                        "{error:?}"
                    )));
                }
            };
            match &ack.mutation {
                HostMutation::Refused(HostRefusal::NotReady(_)) if Instant::now() < typeable => {
                    waited = self.wait(&mut stream, POLL, |_| true, &|| false);
                }
                HostMutation::Refused(why) => return FirstSubmitOutcome::NotSent(why.clone()),
                HostMutation::Indeterminate(why) => break (ack.clone(), Some(why.clone())),
                HostMutation::Confirmed => break (ack, None),
            }
        };
        let busy = before
            .as_ref()
            .is_some_and(|before| before.state == Osc7501State::Working);
        if (ack.started == Some(true) && !busy) || started() {
            return FirstSubmitOutcome::Started;
        }
        let turn = before.and_then(|before| before.turn).or(ack.turn);
        let turn = turn.map(|turn| turn + u64::from(busy));
        let mut rested = !busy;
        let began = |now: &Osc7501Record| {
            rested |= now.rests();
            (rested && now.state == Osc7501State::Working)
                || matches!((turn, now.turn), (Some(old), Some(new)) if new > old)
        };
        match self.wait(&mut stream, waits.start, began, &started) {
            Waited::Reported(_) => FirstSubmitOutcome::Started,
            Waited::Cancelled => FirstSubmitOutcome::Indeterminate(
                "cancelled after the first input was typed".into(),
            ),
            Waited::Silent if busy => FirstSubmitOutcome::Indeterminate(
                "typed while an earlier turn ran; no turn of its own seen".into(),
            ),
            _ => FirstSubmitOutcome::UnconfirmedNotDelivered(
                unclear.unwrap_or_else(|| "the first input was typed but no turn began".into()),
            ),
        }
    }

    fn events(&self) -> Option<Box<dyn HostOscEventStream>> {
        self.host
            .subscribe_osc_events(self.session)
            .inspect_err(|error| tracing::warn!(?error, "OSC events unavailable"))
            .ok()
    }

    fn wait(
        &self,
        stream: &mut Option<Box<dyn HostOscEventStream>>,
        limit: Duration,
        mut wanted: impl FnMut(&Osc7501Record) -> bool,
        settled: &dyn Fn() -> bool,
    ) -> Waited {
        let deadline = Instant::now() + limit;
        loop {
            if settled() {
                return Waited::Reported(None);
            }
            if (self.cancelled)() {
                return Waited::Cancelled;
            }
            let now = Instant::now();
            if now >= deadline {
                return Waited::Silent;
            }
            let until = deadline.min(now + POLL);
            let Some(events) = stream else {
                std::thread::sleep(until - now);
                continue;
            };
            match events.next_event(until) {
                Ok(Some(HostOscEvent::Status7501(status))) if wanted(&status) => {
                    return Waited::Reported(Some(status));
                }
                Ok(Some(HostOscEvent::Status7501(_))) | Err(HostError::Timeout) => {}
                Ok(Some(HostOscEvent::Exited { exit_code })) => {
                    let session = self.session.name;
                    tracing::warn!(session, ?exit_code, "session ended during its first input");
                    return Waited::Exited;
                }
                Ok(None) => return Waited::Exited,
                Err(error) => {
                    tracing::warn!(?error, "OSC events ended during the first input");
                    *stream = None;
                }
            }
        }
    }
}

#[cfg(test)]
mod contract_tests;
