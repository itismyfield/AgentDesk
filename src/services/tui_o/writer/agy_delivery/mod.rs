//! Delivery and terminal replay for a verified agy seal. The channel actor must opt in explicitly.

pub mod boot_recovery;
#[cfg(unix)]
mod live;
pub(crate) mod plan;

#[cfg(unix)]
pub use live::{LiveReplay, LiveTransport};

#[cfg(unix)]
mod producer;
#[cfg(unix)]
pub use producer::{
    ApprovedTurn, Placement, ProduceFailure, can_reattach, prepare_recorded, produce_recorded,
};

#[cfg(unix)]
mod recovery;
#[cfg(unix)]
pub use recovery::{
    Unfinished, custody_open, finish_recorded, finish_unreserved, idle_clear, idle_scan_complete,
    record_custody_scan, recover_custody, unfinished,
};

use std::future::{Future, poll_fn};
use std::num::NonZeroU64;
use std::task::Poll;

pub use plan::{DONE_FOOTER, Piece, Plan, hash};

use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::store::agy_delivery::{
    Attempt, HistoryFloor, Journal, Receipt, Stage, State,
};
pub use crate::services::tui_o::store::agy_delivery::{QueueEvidence, TranscriptSource, TurnLease};
use crate::services::tui_o::store::{ChannelStore, StoreError};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Progress {
    More,
    Complete,
    Held(String),
}

#[derive(Debug)]
pub(crate) enum Error {
    Authority,
    Store(StoreError),
    Unconfirmed(String),
}

impl From<StoreError> for Error {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

pub enum Post {
    Created(NonZeroU64),
    NotSent(String),
    Unknown(String),
}

pub struct Evidence {
    pub id: NonZeroU64,
    pub channel: u64,
    pub bot: u64,
    pub content: String,
    pub correlation: Option<String>,
}

pub trait Transport {
    fn bot(&self) -> Option<NonZeroU64>;
    fn post(&self, channel: u64, piece: &Piece) -> impl Future<Output = Post> + Send;
    fn history_before(
        &self,
        channel: u64,
        before: Option<NonZeroU64>,
    ) -> impl Future<Output = Result<Vec<Evidence>, String>> + Send;
    /// Discord can return an empty page when the bot lacks history permission.
    fn check_history_access(&self, channel: u64)
    -> impl Future<Output = Result<(), String>> + Send;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    SettleSession(Option<uuid::Uuid>),
    ReleaseLease,
}

pub trait Projection {
    fn steering_members(
        &self,
        _: crate::services::tui_o::store::agy_delivery::TurnKey,
        _: uuid::Uuid,
    ) -> impl Future<Output = Result<Vec<String>, String>> + Send {
        std::future::ready(Ok(Vec::new()))
    }

    fn confirm_delivery(
        &self,
        _: TurnLease,
        _: (uuid::Uuid, &[String], Option<&TranscriptSource>),
        _: crate::db::turns::TerminalOutcome,
        _: Option<&str>,
    ) -> impl Future<Output = Result<(), String>> + Send {
        std::future::ready(Ok(()))
    }

    fn apply(
        &self,
        lease: TurnLease,
        effect: Effect,
    ) -> impl Future<Output = Result<(), String>> + Send;

    fn wake_queue(
        &self,
        lease: TurnLease,
    ) -> impl Future<Output = Result<QueueEvidence, String>> + Send;
}

pub(crate) struct Replay<'a> {
    gate: &'a OwnershipGate,
    epoch: u64,
    lease: TurnLease,
    plan: &'a Plan,
    journal: Journal<'a>,
}

impl<'a> Replay<'a> {
    pub(crate) fn open(
        store: &'a mut ChannelStore,
        gate: &'a OwnershipGate,
        epoch: u64,
        lease: TurnLease,
        plan: &'a Plan,
    ) -> Result<Self, Error> {
        Self::open_journal(store, gate, epoch, plan, Some(lease))
    }

    /// Reopens a durable obligation after its original mailbox row or lease has been cleared.
    pub(crate) fn recover(
        store: &'a mut ChannelStore,
        gate: &'a OwnershipGate,
        epoch: u64,
        plan: &'a Plan,
    ) -> Result<Self, Error> {
        Self::open_journal(store, gate, epoch, plan, None)
    }

    fn open_journal(
        store: &'a mut ChannelStore,
        gate: &'a OwnershipGate,
        epoch: u64,
        plan: &'a Plan,
        lease: Option<TurnLease>,
    ) -> Result<Self, Error> {
        Self::under_gate(gate, epoch, plan, || {
            Journal::open(store, plan.stamp(), lease)
        })
    }

    #[cfg(unix)]
    pub(super) fn recover_recorded(
        root: &std::path::Path,
        gate: &'a OwnershipGate,
        epoch: u64,
        plan: &'a Plan,
    ) -> Result<Self, Error> {
        Self::under_gate(gate, epoch, plan, || {
            Journal::open_recorded(root, plan.stamp())
        })
    }

    fn under_gate(
        gate: &'a OwnershipGate,
        epoch: u64,
        plan: &'a Plan,
        open: impl FnOnce() -> Result<Journal<'a>, StoreError>,
    ) -> Result<Self, Error> {
        let journal = gate
            .admit(|current| (current == epoch).then(open))
            .flatten()
            .ok_or(Error::Authority)??;
        Ok(Self {
            gate,
            epoch,
            lease: journal.lease(),
            plan,
            journal,
        })
    }

    pub(crate) fn confirmed_bytes(&self) -> usize {
        let end = self.journal.state().receipts.len();
        self.plan.body[..end]
            .last()
            .map_or(0, |piece| piece.source.end)
    }

    /// Runs one durable transition. Reopen after a Store or Authority error.
    pub(crate) async fn advance(
        &mut self,
        port: &impl Transport,
        gate_lease: &impl super::DeliveryLease,
        projection: &impl Projection,
    ) -> Result<Progress, Error> {
        if self.gate.current().epoch() != Some(self.epoch) {
            return Err(Error::Authority);
        }
        let Some(bot) = port.bot() else {
            return Ok(Progress::Held(
                "agy delivery bot identity is missing".into(),
            ));
        };
        let match_bot = |receipt: &Receipt| receipt.bot == bot;
        let state = self.journal.state();
        if !state.cards_settled() {
            return Ok(Progress::Held("agy activity remains in custody".into()));
        }
        if !state
            .receipts
            .iter()
            .chain(state.footer.iter())
            .all(match_bot)
        {
            return Ok(Progress::Held(
                "agy delivery bot differs from saved receipts".into(),
            ));
        }
        let lease = self.lease;
        match state.ended {
            None => {
                let index = state.receipts.len();
                if let Some(piece) = self.plan.body.get(index) {
                    return self
                        .deliver(port, gate_lease, piece, index as u64, false, bot)
                        .await;
                }
                self.commit(|state| state.ended = Some(Stage::Footer))
            }
            Some(Stage::Footer) => {
                let serial = self.plan.body.len() as u64;
                self.deliver(port, gate_lease, &self.plan.footer, serial, true, bot)
                    .await
            }
            Some(Stage::Settle) => {
                let outcome = self.plan.outcome();
                let transcript = state.live.as_ref().and_then(|live| live.transcript.clone());
                let body = self.plan.done_body();
                let live = state
                    .live
                    .as_ref()
                    .map(|live| (live.execution_nonce, live.inputs.clone()));
                let execution = live.as_ref().map(|(execution, _)| *execution);
                self.project(
                    async {
                        if let Some((execution, inputs)) = &live {
                            projection
                                .confirm_delivery(
                                    lease,
                                    (*execution, inputs, transcript.as_ref()),
                                    outcome,
                                    body,
                                )
                                .await?;
                        }
                        projection
                            .apply(lease, Effect::SettleSession(execution))
                            .await
                    },
                    Stage::Release,
                )
                .await
            }
            Some(Stage::Release) => {
                self.project(
                    async { projection.apply(lease, Effect::ReleaseLease).await },
                    Stage::Queue,
                )
                .await
            }
            Some(Stage::Queue) => {
                self.project(
                    async {
                        match projection.wake_queue(lease).await? {
                            QueueEvidence::CheckedEmpty | QueueEvidence::DurableHandoff => Ok(()),
                        }
                    },
                    Stage::Complete,
                )
                .await
            }
            Some(Stage::Complete) => Ok(Progress::Complete),
        }
    }

    async fn deliver(
        &mut self,
        port: &impl Transport,
        lease: &impl super::DeliveryLease,
        piece: &Piece,
        serial: u64,
        footer: bool,
        bot: NonZeroU64,
    ) -> Result<Progress, Error> {
        let channel = self.plan.key.destination.get();
        let Some(_held) = lease.try_acquire(channel, serial) else {
            return Ok(Progress::Held("agy delivery lease busy".into()));
        };
        let message = match self.journal.state().attempt {
            None => return self.commit(|state| state.attempt = Some(Attempt::Prepared)),
            Some(Attempt::Prepared) => {
                let floor = if self.journal.state().receipts.is_empty() {
                    match history_floor(port, channel).await {
                        Ok(floor) => Some(floor),
                        Err(reason) => return Ok(Progress::Held(reason)),
                    }
                } else {
                    None
                };
                let gate = self.gate;
                let epoch = self.epoch;
                let post = guarded(
                    gate,
                    epoch,
                    async { port.post(channel, piece).await },
                    || Ok(self.journal.commit(|state| state.hand_off(floor, bot))?),
                );
                let outcome = tokio::time::timeout(super::deliver::POST_TIMEOUT, post)
                    .await
                    .unwrap_or_else(|error| Ok(Post::Unknown(error.to_string())))?;
                match outcome {
                    Post::Created(id) => id,
                    Post::NotSent(reason) => {
                        self.commit(|state| state.attempt = Some(Attempt::Prepared))?;
                        return Ok(Progress::Held(reason));
                    }
                    Post::Unknown(reason) => {
                        return Ok(Progress::Held(format!(
                            "agy POST awaits exact confirmation: {reason}"
                        )));
                    }
                }
            }
            Some(Attempt::HandedOff | Attempt::HandedOffWithHistory { .. }) => {
                match self.confirm(port, piece, bot).await {
                    Ok(id) => id,
                    Err(Error::Unconfirmed(reason)) => return Ok(Progress::Held(reason)),
                    Err(error) => return Err(error),
                }
            }
        };
        let state = self.journal.state();
        if state
            .receipts
            .iter()
            .any(|receipt| receipt.message == message)
        {
            return Ok(Progress::Held(
                "agy receipt belongs to an earlier piece".into(),
            ));
        }
        self.commit(|state| {
            let receipt = Receipt { message, bot };
            state.attempt = None;
            if footer {
                state.footer = Some(receipt);
                state.ended = Some(Stage::Settle);
            } else {
                state.receipts.push(receipt);
            }
        })
    }

    async fn confirm(
        &self,
        port: &impl Transport,
        piece: &Piece,
        bot: NonZeroU64,
    ) -> Result<NonZeroU64, Error> {
        let channel = self.plan.key.destination.get();
        let state = self.journal.state();
        let (from, anchored) = match state.attempt {
            Some(Attempt::HandedOffWithHistory { floor, bot: saved }) => {
                if saved != bot {
                    return Err(Error::Unconfirmed(
                        "agy delivery bot differs from saved attempt".into(),
                    ));
                }
                let from = match floor {
                    HistoryFloor::Empty => 0,
                    HistoryFloor::After(id) => snowflake_millisecond_start(id.get()),
                };
                (from, true)
            }
            _ => (
                state
                    .receipts
                    .last()
                    .map_or(self.plan.key.id.get().saturating_add(1), |receipt| {
                        snowflake_millisecond_start(receipt.message.get())
                    }),
                false,
            ),
        };
        confirm_piece(
            (self.gate, self.epoch),
            port,
            channel,
            piece,
            bot,
            from,
            anchored,
        )
        .await
    }

    async fn project(
        &mut self,
        projection: impl Future<Output = Result<(), String>>,
        next: Stage,
    ) -> Result<Progress, Error> {
        let result = guarded(self.gate, self.epoch, projection, || Ok(())).await?;
        match result {
            Ok(()) => self.commit(|state| state.ended = Some(next)),
            Err(reason) => Ok(Progress::Held(reason)),
        }
    }

    fn commit(&mut self, update: impl FnOnce(&mut State)) -> Result<Progress, Error> {
        self.gate
            .admit(|current| (current == self.epoch).then(|| self.journal.commit(update)))
            .flatten()
            .ok_or(Error::Authority)??;
        Ok(Progress::More)
    }
}

async fn confirm_piece(
    (gate, epoch): (&OwnershipGate, u64),
    port: &impl Transport,
    channel: u64,
    piece: &Piece,
    bot: NonZeroU64,
    from: u64,
    anchored: bool,
) -> Result<NonZeroU64, Error> {
    let mut before = None;
    let mut candidate = None;
    let echo_hash = piece.echo_hash();
    loop {
        let page = guarded(
            gate,
            epoch,
            super::confirm::bounded(port.history_before(channel, before)),
            || Ok(()),
        )
        .await?
        .map_err(Error::Unconfirmed)?;
        if let Some(before) = before
            && page.iter().any(|evidence| evidence.id >= before)
        {
            return Err(Error::Unconfirmed("agy history did not advance".into()));
        }
        for evidence in page.iter().filter(|evidence| evidence.id.get() >= from) {
            if evidence.channel != channel
                || evidence.bot != bot.get()
                || evidence.correlation.as_deref() != Some(piece.correlation.as_str())
            {
                continue;
            }
            if hash(evidence.content.trim_end()) != echo_hash
                || candidate.is_some_and(|id| id != evidence.id)
            {
                return Err(Error::Unconfirmed(
                    "agy receipt correlation conflict".into(),
                ));
            }
            candidate = Some(evidence.id);
        }
        let oldest = page.iter().map(|evidence| evidence.id).min();
        if page.len() < super::confirm::HISTORY_PAGE || oldest.is_some_and(|id| id.get() < from) {
            if anchored && page.is_empty() && candidate.is_some() {
                guarded(
                    gate,
                    epoch,
                    super::confirm::bounded(port.check_history_access(channel)),
                    || Ok(()),
                )
                .await?
                .map_err(Error::Unconfirmed)?;
            }
            return candidate
                .ok_or_else(|| Error::Unconfirmed("agy POST remains unconfirmed".into()));
        }
        before = oldest;
    }
}

fn snowflake_millisecond_start(id: u64) -> u64 {
    id >> 22 << 22
}

async fn history_floor(port: &impl Transport, channel: u64) -> Result<HistoryFloor, String> {
    let page = super::confirm::bounded(port.history_before(channel, None)).await?;
    if page.iter().any(|evidence| evidence.channel != channel) {
        return Err("agy history differs from destination".into());
    }
    if let Some(latest) = page.iter().map(|evidence| evidence.id).max() {
        return Ok(HistoryFloor::After(latest));
    }
    super::confirm::bounded(port.check_history_access(channel)).await?;
    Ok(HistoryFloor::Empty)
}

async fn guarded<T>(
    gate: &OwnershipGate,
    epoch: u64,
    request: impl Future<Output = T>,
    before: impl FnOnce() -> Result<(), Error>,
) -> Result<T, Error> {
    let mut updates = gate.subscribe();
    let mut before = Some(before);
    let mut request = std::pin::pin!(request);
    let run = poll_fn(|cx| {
        gate.admit(|current| {
            if current != epoch {
                return Poll::Ready(Err(Error::Authority));
            }
            if let Some(before) = before.take() {
                before()?;
            }
            request.as_mut().poll(cx).map(Ok)
        })
        .unwrap_or(Poll::Ready(Err(Error::Authority)))
    });
    tokio::select! {
        biased;
        _ = updates.changed() => Err(Error::Authority),
        result = run => result,
    }
}

#[cfg(all(test, unix))]
mod agy_delivery_tests;

#[cfg(all(test, unix))]
pub(crate) async fn check_recovered_delivery(
    root: &std::path::Path,
    launch: &crate::services::agy_acp::relay::launch::RelayLaunch,
    request: crate::services::agy_acp::relay::launch::RecordedRequest<'_>,
    gate: &OwnershipGate,
    answered: bool,
) {
    use crate::services::agy_acp::relay::launch::{RecordedObserver, prompt_recorded};
    use crate::services::agy_acp::relay::output::RecordedPrompt;
    use agy_delivery_tests::{Delivery, Effects, Wire};

    struct Observer<'a> {
        live: LiveReplay<'a>,
        plan: Option<Plan>,
    }
    impl RecordedObserver for Observer<'_> {
        fn may_recover(&self) -> bool {
            self.live.may_recover()
        }

        async fn discard(&mut self, _: &str) -> Result<(), String> {
            Ok(())
        }

        async fn bind(&mut self, _: &str) -> Result<(), String> {
            Ok(())
        }

        async fn observed(&mut self, prompt: &RecordedPrompt) -> Result<(), String> {
            if prompt.terminal.is_some() {
                self.plan = Some(self.live.seal(prompt, None, &[]).unwrap());
            }
            Ok(())
        }
    }
    let lease = TurnLease {
        key: request.key,
        revision: NonZeroU64::MIN,
    };
    let epoch = gate.acquired();
    let execution = launch.header().execution_nonce;
    let live = LiveReplay::reserve_recorded(root, gate, epoch, lease, (execution, &[], None), None)
        .unwrap();
    let mut observer = Observer { live, plan: None };
    prompt_recorded(launch, request, (gate, epoch), &mut observer)
        .await
        .unwrap();
    assert!(!observer.live.may_recover());
    let plan = observer.plan.unwrap();
    drop(observer.live);
    assert!(
        LiveReplay::reserve_recorded(root, gate, epoch, lease, (execution, &[], None), None)
            .is_err()
    );
    let port = Wire::default();
    let effects = Effects::default();
    for _ in 0..2 {
        assert!(
            finish_recorded(root, gate, epoch, &plan, &port, &Delivery, &effects)
                .await
                .unwrap()
        );
        let replay = Replay::recover_recorded(root, gate, epoch, &plan).unwrap();
        assert_eq!(replay.journal.state().receipts.len(), usize::from(answered));
        assert!(replay.journal.state().footer.is_some());
    }
    assert_eq!(
        port.messages
            .lock()
            .unwrap()
            .iter()
            .filter(|m| m.content == "answer")
            .count(),
        usize::from(answered)
    );
}
