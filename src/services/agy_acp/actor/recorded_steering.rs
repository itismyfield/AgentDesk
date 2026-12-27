use std::collections::HashMap;
use std::future::poll_fn;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};
use std::task::Poll;

use sqlx::PgPool;
use tokio::sync::{Mutex as TurnLock, MutexGuard, watch};

use crate::domain::provider::ProviderKind;
use crate::services::agy_acp::dialect::Dialect;
use crate::services::agy_acp::relay::output::recorded_prompt;
use crate::services::agy_acp::relay::{
    Header, SteerRequest, Steered, fence_steering, observe_steering_at_barrier, steering_outcome,
    submit_steering,
};
use crate::services::agy_acp::steering::{Joined, join, message_owner, retract};
use crate::services::provider::{CancelSource, CancelToken, cancel_requested};
use crate::services::tui_o::ownership::{self, OwnershipGate};
use crate::services::tui_o::store::agy_delivery::TurnKey;

const STEERING_REPLY: std::time::Duration = std::time::Duration::from_secs(10);

static ACTIVE: LazyLock<Mutex<HashMap<u64, Arc<Active>>>> = LazyLock::new(Default::default);

pub struct Active {
    key: TurnKey,
    header: Header,
    dir: PathBuf,
    epoch: u64,
    dialect: Dialect,
    gate: Arc<OwnershipGate>,
    gateway: u64,
    cancel: Option<Arc<CancelToken>>,
    open: TurnLock<bool>,
    recovered: OnceLock<watch::Receiver<()>>,
}

pub(crate) struct SteeringSeat(Arc<Active>);

impl SteeringSeat {
    pub(crate) fn register(
        dir: &Path,
        header: &Header,
        key: TurnKey,
        epoch: u64,
        (dialect, gate, gateway): (Dialect, Option<Arc<OwnershipGate>>, u64),
        cancel: Option<Arc<CancelToken>>,
    ) -> Self {
        let seat = Arc::new(Active {
            key,
            header: header.clone(),
            dir: dir.to_owned(),
            epoch,
            dialect,
            gate: gate.unwrap_or_else(|| ownership::gate(dialect.id())),
            gateway,
            cancel,
            open: TurnLock::new(true),
            recovered: OnceLock::new(),
        });
        ACTIVE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.destination.get(), seat.clone());
        Self(seat)
    }

    pub(crate) async fn closing(&self) -> MutexGuard<'_, bool> {
        self.0.open.lock().await
    }

    pub(crate) fn publish(&self, progress: watch::Receiver<()>) {
        let _ = self.0.recovered.set(progress);
    }
}

impl Drop for SteeringSeat {
    fn drop(&mut self) {
        let mut entries = ACTIVE.lock().unwrap_or_else(PoisonError::into_inner);
        let channel = self.0.key.destination.get();
        if entries
            .get(&channel)
            .is_some_and(|seat| Arc::ptr_eq(seat, &self.0))
        {
            entries.remove(&channel);
        }
    }
}

pub fn active(channel: u64) -> Option<Arc<Active>> {
    ACTIVE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&channel)
        .cloned()
}

pub fn cancel_recovered(key: TurnKey, execution: uuid::Uuid) -> bool {
    let Some(cancel) = active(key.destination.get())
        .filter(|seat| {
            seat.key == key
                && seat.header.execution_nonce == execution
                && seat.recovered.get().is_some()
        })
        .and_then(|seat| seat.cancel.clone())
    else {
        return false;
    };
    cancel.set_cancel_source_kind(CancelSource::ExplicitStop);
    cancel.publish_cancel("explicit_stop");
    true
}

#[derive(Debug, PartialEq, Eq)]
pub enum SteeringOffer {
    Queue,
    Joined,
    Held,
}

type RecordJoined = fn(&ProviderKind, u64, u64) -> Result<(), String>;

pub async fn prior_offer(
    pool: &PgPool,
    channel: u64,
    message: u64,
    provider: ProviderKind,
    record: RecordJoined,
) -> SteeringOffer {
    use SteeringOffer::{Held, Joined, Queue};
    match message_owner(pool, channel, message).await {
        Ok(Some((true, false))) => persist(provider, channel, message, record).await,
        Ok(Some((true, true))) => Joined,
        Ok(None) => Queue,
        Ok(Some((false, _))) | Err(_) => Held,
    }
}

async fn persist(
    provider: ProviderKind,
    channel: u64,
    message: u64,
    record: RecordJoined,
) -> SteeringOffer {
    let write = move || record(&provider, channel, message);
    if crate::domain::human_input::is_discord_key(message) {
        match tokio::task::spawn_blocking(write).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::warn!(%error, "joined input not recorded"),
            Err(error) => tracing::warn!(%error, "joined input record panicked"),
        }
    }
    SteeringOffer::Joined
}

impl Active {
    pub(crate) fn recovered(&self, header: &Header, key: TurnKey) -> Option<watch::Receiver<()>> {
        (self.key == key && &self.header == header)
            .then(|| self.recovered.get().cloned())
            .flatten()
    }

    async fn withdraw(&self, pool: &PgPool, message: u64) -> SteeringOffer {
        match retract(pool, self.key, self.header.execution_nonce, message).await {
            Ok(true) => SteeringOffer::Queue,
            Ok(false) | Err(_) => SteeringOffer::Held,
        }
    }

    async fn judge(&self, pool: &PgPool, message: u64, wait: std::time::Duration) -> SteeringOffer {
        let relay = (self.dir.as_path(), &self.header, self.key);
        match steering_outcome(relay, message, wait).await {
            Ok(Steered::Declined) => self.withdraw(pool, message).await,
            Ok(Steered::Absent | Steered::Joined | Steered::Started | Steered::Refused) => {
                SteeringOffer::Joined
            }
            Ok(Steered::Silent) => SteeringOffer::Held,
            Err(error) => {
                tracing::warn!(channel = self.key.destination.get(), %error, "agy steering reply unreadable");
                SteeringOffer::Held
            }
        }
    }

    pub async fn offer(
        &self,
        pool: &PgPool,
        token: &str,
        message: u64,
        original: String,
        admit: impl Fn(&mut dyn FnMut()) -> bool + Send + Sync,
        record_joined: RecordJoined,
    ) -> SteeringOffer {
        let open = self.open.lock().await;
        let (key, header) = (self.key, &self.header);
        let (channel, provider) = (key.destination.get(), self.dialect.provider());
        let prior = prior_offer(pool, channel, message, provider, record_joined);
        let streams = self.dialect.streams();
        if !*open
            || !(streams || super::super::ENABLED.load(std::sync::atomic::Ordering::Relaxed))
            || self.gate.current().epoch() != Some(self.gateway)
            || cancel_requested(self.cancel.as_deref())
        {
            return prior.await;
        }
        let (dir, log) = (self.dir.clone(), header.clone());
        match tokio::task::spawn_blocking(move || recorded_prompt(&dir, &log, key)).await {
            Ok(Ok(Some(prompt))) if prompt.terminal.is_none() => {}
            Ok(Ok(_)) => return prior.await,
            _ => return SteeringOffer::Held,
        }
        let owner = (self.dialect.id(), token);
        let allowed = || admit(&mut || {});
        let joined = join(pool, key, header, owner, message, &original, allowed).await;
        let offer = match joined {
            Ok(Joined::AlreadyOwned) if streams => {
                self.judge(pool, message, std::time::Duration::ZERO).await
            }
            Ok(Joined::AlreadyOwned) => SteeringOffer::Joined,
            Ok(Joined::Closed) => SteeringOffer::Queue,
            Ok(Joined::New) => self.submit(pool, message, original, admit).await,
            Err(error) => {
                tracing::warn!(channel, %error, "agy steering custody held");
                SteeringOffer::Held
            }
        };
        if offer == SteeringOffer::Joined && message != self.key.id.get() {
            return persist(self.dialect.provider(), channel, message, record_joined).await;
        }
        offer
    }

    async fn submit(
        &self,
        pool: &PgPool,
        message: u64,
        original: String,
        admit: impl Fn(&mut dyn FnMut()) -> bool + Send + Sync,
    ) -> SteeringOffer {
        let (gate, key, epoch) = (&self.gate, self.key, self.epoch);
        let request = SteerRequest {
            header: self.header.clone(),
            epoch,
            key,
            message,
            original,
        };
        let started = AtomicBool::new(false);
        let mut submit = std::pin::pin!(submit_steering(&self.dir, request, &started));
        let failed = |reason| Poll::Ready(Err(std::io::Error::other(reason)));
        let result = poll_fn(|cx| {
            let mut result = failed("agy steering stopped");
            admit(&mut || {
                result = gate
                    .admit(|epoch| {
                        if epoch != self.gateway {
                            return failed("agy steering gateway changed");
                        }
                        let mut poll = || {
                            use crate::services::hosted_launch::clear_epoch::admit_recorded;
                            admit_recorded(key.destination.get(), || submit.as_mut().poll(cx))
                                .unwrap_or_else(|error| Poll::Ready(Err(error)))
                        };
                        match &self.cancel {
                            Some(cancel) => cancel
                                .with_live_admission(poll)
                                .unwrap_or_else(|| failed("agy steering was cancelled")),
                            None => poll(),
                        }
                    })
                    .unwrap_or_else(|| failed("agy steering gateway held"));
            });
            result
        })
        .await;
        let result = match result {
            Err(_) if started.load(Ordering::Relaxed) => {
                let (dir, header) = (&self.dir, &self.header);
                match fence_steering(dir, header.clone(), epoch, key, message).await {
                    Ok(end) => {
                        observe_steering_at_barrier(dir, header, key, message, epoch, end).await
                    }
                    Err(error) => Err(error),
                }
            }
            Err(_) => Ok(false),
            result => result,
        };
        match result {
            Ok(true) if self.dialect.streams() => self.judge(pool, message, STEERING_REPLY).await,
            Ok(true) => SteeringOffer::Joined,
            Ok(false) => self.withdraw(pool, message).await,
            Err(error) => {
                tracing::warn!(channel = self.key.destination.get(), %error, "agy steering prefix held");
                SteeringOffer::Held
            }
        }
    }
}
