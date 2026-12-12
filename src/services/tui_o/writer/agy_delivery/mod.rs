//! Delivery and terminal replay for a verified agy seal. The channel actor must opt in explicitly.

pub(crate) mod plan;

use std::future::{Future, poll_fn};
use std::num::NonZeroU64;
use std::task::Poll;

pub use plan::{DONE_FOOTER, Piece, Plan, hash};

use crate::services::tui_o::ownership::OwnershipGate;
pub use crate::services::tui_o::store::agy_delivery::TurnLease;
use crate::services::tui_o::store::agy_delivery::{
    Attempt, HistoryFloor, Journal, PendingJournal, Receipt, Stage, State,
};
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
    Unknown,
}

pub struct Evidence {
    pub id: NonZeroU64,
    pub channel: u64,
    pub bot: u64,
    pub content: String,
    pub correlation: Option<String>,
}

pub trait Transport: Sync {
    fn bot(&self) -> Option<NonZeroU64>;
    fn prepare_post(
        &self,
        channel: u64,
        piece: &Piece,
    ) -> impl Future<Output = Result<impl Future<Output = Post> + Send, String>> + Send;
    fn post(&self, channel: u64, piece: &Piece) -> impl Future<Output = Post> + Send {
        async move {
            match self.prepare_post(channel, piece).await {
                Ok(request) => request.await,
                Err(reason) => Post::NotSent(reason),
            }
        }
    }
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
    ClearInflight,
    ReleaseLease,
}

pub enum QueueEvidence {
    CheckedEmpty,
    DurableHandoff,
}

pub trait Projection {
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

impl PendingJournal {
    pub fn routed(&self) -> bool {
        self.recorded.origin.is_some()
    }

    pub async fn resume(
        &self,
        root: &std::path::Path,
        scope: Option<&crate::services::cluster::intake_router_hook::owner_record::output::Scope>,
        local: Option<&str>,
        port: &impl Transport,
        leases: &impl super::DeliveryLease,
        projection: &impl Projection,
    ) -> Result<(), String> {
        use crate::services::provider::ProviderKind;
        use crate::services::tui_o::{ownership, store::OStore};
        let key = self.lease.key;
        let channel = key.destination.get();
        let origin = self.recorded.origin.as_ref();
        let plan = Plan::derive(
            plan::Seal {
                key,
                last_seq: self.last_seq,
                terminal: self.recorded.terminal.clone(),
            },
            origin,
        )?;
        if plan.fingerprint != self.fingerprint {
            return Err("agy recorded delivery fingerprint mismatch".into());
        }
        let gate = match origin {
            Some(origin) => {
                let generation =
                    origin.recorded_generation(local.ok_or("agy executor missing")?)?;
                let scope = scope.ok_or("agy output PG unavailable")?;
                let guard = scope
                    .acquire(
                        &channel.to_string(),
                        &plan.footer.payload,
                        plan.footer.output_origin.as_ref(),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                drop(guard);
                std::sync::Arc::new(OwnershipGate::for_execution(generation))
            }
            None => ownership::gate(ProviderKind::Antigravity.as_str()),
        };
        let epoch = gate.current().epoch().ok_or("agy gateway not owned")?;
        let store = OStore::existing(root).ok_or("agy store missing")?;
        let era = store
            .read_era()
            .map_err(|e| format!("{e:?}"))?
            .ok_or("agy era missing")?;
        let mut store = store
            .open_channel(&era, channel)
            .map_err(|e| format!("{e:?}"))?
            .ok_or("agy channel missing")?;
        let mut replay =
            Replay::recover(&mut store, &gate, epoch, &plan).map_err(|e| format!("{e:?}"))?;
        if replay.lease != self.lease {
            return Err("agy lease revision changed".into());
        }
        loop {
            let _authority = if matches!(
                replay.journal.state().ended,
                Some(Stage::Inflight | Stage::Release | Stage::Queue)
            ) {
                Some(
                    crate::services::cluster::intake_router_hook::owner_record::output::acquire(
                        scope,
                        &channel.to_string(),
                        &plan.footer.payload,
                        plan.footer.output_origin.as_ref(),
                    )
                    .await
                    .map_err(|error| error.to_string())?,
                )
            } else {
                None
            };
            match replay
                .advance(port, leases, projection)
                .await
                .map_err(|e| format!("{e:?}"))?
            {
                Progress::Complete => return Ok(()),
                Progress::Held(reason) => return Err(reason),
                Progress::More => {}
            }
        }
    }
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
        let journal = gate
            .admit(|current| (current == epoch).then(|| Journal::open(store, plan.stamp(), lease)))
            .flatten()
            .ok_or(Error::Authority)?;
        let journal = journal?;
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
        if state.version == 1 && state.ended != Some(Stage::Complete) {
            return Ok(Progress::Held(
                "agy v1 journal lacks a sealed source".into(),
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
            Some(Stage::Inflight) => {
                self.project(
                    async { projection.apply(lease, Effect::ClearInflight).await },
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
                let floor = match history_floor(port, channel).await {
                    Ok(floor) => floor,
                    Err(reason) => return Ok(Progress::Held(reason)),
                };
                let post = async {
                    let request = match port.prepare_post(channel, piece).await {
                        Ok(request) => request,
                        Err(reason) => return Ok(Post::NotSent(reason)),
                    };
                    guarded(self.gate, self.epoch, request, || {
                        Ok(self.journal.commit(|state| {
                            state.attempt = Some(Attempt::HandedOffWithHistory { floor, bot });
                        })?)
                    })
                    .await
                };
                let outcome = match tokio::time::timeout(super::deliver::POST_TIMEOUT, post).await {
                    Ok(post) => post?,
                    Err(_) => Post::Unknown,
                };
                match outcome {
                    Post::Created(id) => id,
                    Post::NotSent(reason) => {
                        if self.journal.state().attempt != Some(Attempt::Prepared) {
                            self.commit(|state| state.attempt = Some(Attempt::Prepared))?;
                        }
                        return Ok(Progress::Held(reason));
                    }
                    Post::Unknown => {
                        return Ok(Progress::Held("agy POST awaits exact confirmation".into()));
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
                state.ended = Some(Stage::Inflight);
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
        let Some(Attempt::HandedOffWithHistory { floor, bot: saved }) = state.attempt else {
            return Err(Error::Unconfirmed("agy history boundary missing".into()));
        };
        if saved != bot {
            return Err(Error::Unconfirmed(
                "agy delivery bot differs from saved attempt".into(),
            ));
        }
        let from = match floor {
            HistoryFloor::Empty => 0,
            HistoryFloor::After(id) => snowflake_millisecond_start(id.get()),
        };
        let mut before = None;
        let mut candidate = None;
        loop {
            let page = guarded(
                self.gate,
                self.epoch,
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
                if hash(&evidence.content) != piece.payload_hash
                    || candidate.is_some_and(|id| id != evidence.id)
                {
                    return Err(Error::Unconfirmed(
                        "agy receipt correlation conflict".into(),
                    ));
                }
                candidate = Some(evidence.id);
            }
            let oldest = page.iter().map(|evidence| evidence.id).min();
            if page.len() < super::confirm::HISTORY_PAGE || oldest.is_some_and(|id| id.get() < from)
            {
                if page.is_empty() && candidate.is_some() {
                    guarded(
                        self.gate,
                        self.epoch,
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

#[cfg(all(feature = "test-support", unix))]
pub mod replay_test_support;
