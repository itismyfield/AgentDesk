//! The one OSC event loop every host adapter shares, and the first-input wait built on it.

use std::time::{Duration, Instant};

use super::model::{
    HostError, HostMutation, HostOscEvent, HostRefusal, HostSessionRef, Osc7501Record,
    Osc7501State, SubmitAck,
};
use super::traits::{HostOscEventStream, InteractiveSessionHost};

/// A core restart was measured at 3.3 to 3.9 s, repeated restarts at over 15 s.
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
    /// The next decoded line; `None` is one this boundary does not use, `Timeout` is `deadline`.
    fn next_raw(&mut self, deadline: Instant) -> Result<Option<HostOscEvent>, HostError>;
}

pub(super) enum OscConnection {
    Open(Option<Osc7501Record>, Box<dyn OscRawConnection>),
    Gone,
}

pub(super) trait OscRawConnector: Send {
    /// Opens the event source, then reads the current state, so nothing between them is lost.
    fn connect(&mut self) -> Result<OscConnection, HostError>;
}

pub(super) struct ReconnectingOscStream<C> {
    connector: C,
    connection: Option<Box<dyn OscRawConnection>>,
    /// A host repeats the program's state with news about its tasks; a repeat is not an event.
    reported: Option<Osc7501State>,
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

    fn exit(&mut self, exit_code: Option<i32>) -> Result<Option<HostOscEvent>, HostError> {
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
                match self.connector.connect() {
                    Ok(OscConnection::Gone) => return self.exit(None),
                    Ok(OscConnection::Open(status, connection)) => {
                        self.connection = Some(connection);
                        self.reported = status.map(|status| status.state);
                        if let Some(status) = status {
                            return Ok(Some(HostOscEvent::Status7501(status)));
                        }
                    }
                    Err(broken) => self.pause(broken, deadline)?,
                }
                continue;
            };
            match connection.next_raw(deadline) {
                Ok(Some(HostOscEvent::Exited { exit_code })) => return self.exit(exit_code),
                Ok(Some(HostOscEvent::Status7501(status))) => {
                    self.failures = 0;
                    if self.reported.replace(status.state) != Some(status.state) {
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
    /// A turn began, or a stop took the typed input over.
    Started,
    NotSent(HostRefusal),
    /// The text may have been typed, but no turn began: it is not delivered.
    UnconfirmedNotDelivered(String),
}

/// The first input of a newly created session.
pub struct FirstInput<'a> {
    pub host: &'a dyn InteractiveSessionHost,
    pub session: HostSessionRef<'a>,
    pub cancelled: &'a dyn Fn() -> bool,
    /// Whether the provider's own record already shows the input.
    pub recorded: &'a dyn Fn() -> bool,
}

pub(super) struct FirstInputWaits {
    pub ready: Duration,
    pub start: Duration,
}

enum Waited {
    /// A wanted status, or `None` when the provider's record settled the wait first.
    Reported(Option<Osc7501Record>),
    Silent,
    Exited,
    Cancelled,
}

impl FirstInput<'_> {
    /// Waits for the TUI's first status, whatever it is; `false` when the session is gone.
    pub fn await_status(&self) -> bool {
        let mut stream = self.events();
        !matches!(
            self.wait(&mut stream, FIRST_STATUS_WAIT, |_| true, &|| false),
            Waited::Exited
        )
    }

    pub fn submit(
        &self,
        send: impl FnOnce() -> Result<SubmitAck, HostError>,
    ) -> FirstSubmitOutcome {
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
        send: impl FnOnce() -> Result<SubmitAck, HostError>,
    ) -> FirstSubmitOutcome {
        let mut stream = self.events();
        let before = match self.wait(&mut stream, waits.ready, |_| true, &|| false) {
            Waited::Reported(status) => status,
            Waited::Silent => {
                tracing::warn!(
                    session = self.session.name,
                    "no OSC 7501 before first input"
                );
                None
            }
            Waited::Exited => return FirstSubmitOutcome::NotSent(HostRefusal::TargetMissing),
            Waited::Cancelled => {
                return FirstSubmitOutcome::NotSent(HostRefusal::Precondition(
                    "cancelled before the first input".into(),
                ));
            }
        };
        let ack = match send() {
            Ok(ack) => ack,
            Err(error) => {
                return FirstSubmitOutcome::NotSent(HostRefusal::Precondition(format!(
                    "{error:?}"
                )));
            }
        };
        let unclear = match ack.mutation {
            HostMutation::Refused(why) => return FirstSubmitOutcome::NotSent(why),
            HostMutation::Indeterminate(why) => Some(why),
            HostMutation::Confirmed => None,
        };
        if ack.started == Some(true) || (self.recorded)() {
            return FirstSubmitOutcome::Started;
        }
        match self.wait(
            &mut stream,
            waits.start,
            |now| began(before, now),
            self.recorded,
        ) {
            Waited::Reported(_) | Waited::Cancelled => FirstSubmitOutcome::Started,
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
        wanted: impl Fn(Osc7501Record) -> bool,
        settled: &dyn Fn() -> bool,
    ) -> Waited {
        let deadline = Instant::now() + limit;
        loop {
            if (self.cancelled)() {
                return Waited::Cancelled;
            }
            if settled() {
                return Waited::Reported(None);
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
                Ok(Some(HostOscEvent::Status7501(status))) if wanted(status) => {
                    return Waited::Reported(Some(status));
                }
                Ok(Some(HostOscEvent::Status7501(_))) | Err(HostError::Timeout) => {}
                Ok(Some(HostOscEvent::Exited { .. }) | None) => return Waited::Exited,
                Err(error) => {
                    tracing::warn!(?error, "OSC events ended during the first input");
                    *stream = None;
                }
            }
        }
    }
}

fn began(before: Option<Osc7501Record>, now: Osc7501Record) -> bool {
    now.state == Osc7501State::Working
        || before.is_some_and(|before| {
            matches!((before.turn, now.turn), (Some(old), Some(new)) if new > old)
                || (now.state != before.state && now.state != Osc7501State::Idle)
        })
}
