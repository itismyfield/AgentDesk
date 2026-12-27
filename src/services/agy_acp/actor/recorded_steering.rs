use std::collections::HashMap;
use std::future::poll_fn;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};
use std::task::Poll;

use sqlx::PgPool;
use tokio::sync::{Mutex as TurnLock, MutexGuard, watch};

use crate::services::agy_acp::dialect::Dialect;
use crate::services::agy_acp::relay::{
    Header, SteerRequest, Steered, fence_steering, observe_steering_at_barrier, steering_outcome,
    submit_steering,
};
use crate::services::agy_acp::steering::{Joined, join, owns_message, retract};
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
        record_joined: fn(&crate::domain::provider::ProviderKind, u64, u64) -> Result<(), String>,
    ) -> SteeringOffer {
        let open = self.open.lock().await;
        let gate = &self.gate;
        let streams = self.dialect.streams();
        if !*open
            || !(streams || super::super::ENABLED.load(std::sync::atomic::Ordering::Relaxed))
            || gate.current().epoch() != Some(self.gateway)
            || cancel_requested(self.cancel.as_deref())
        {
            return match owns_message(pool, self.key.destination.get(), message).await {
                Ok(true) => SteeringOffer::Joined,
                Ok(false) => SteeringOffer::Queue,
                Err(_) => SteeringOffer::Held,
            };
        }
        let snapshot = {
            let (dir, header, key) = (self.dir.clone(), self.header.clone(), self.key);
            tokio::task::spawn_blocking(move || {
                crate::services::agy_acp::relay::output::recorded_prompt(&dir, &header, key)
            })
            .await
        };
        match snapshot {
            Ok(Ok(Some(prompt))) if prompt.terminal.is_none() => {}
            Ok(Ok(_)) => {
                return match owns_message(pool, self.key.destination.get(), message).await {
                    Ok(true) => SteeringOffer::Joined,
                    Ok(false) => SteeringOffer::Queue,
                    Err(_) => SteeringOffer::Held,
                };
            }
            _ => return SteeringOffer::Held,
        }
        let owner = (self.dialect.id(), token);
        let allowed = || admit(&mut || {});
        match join(
            pool,
            self.key,
            &self.header,
            owner,
            message,
            &original,
            allowed,
        )
        .await
        {
            Ok(Joined::AlreadyOwned) if streams => {
                return self.judge(pool, message, std::time::Duration::ZERO).await;
            }
            Ok(Joined::AlreadyOwned) => return SteeringOffer::Joined,
            Ok(Joined::Closed) => return SteeringOffer::Queue,
            Ok(Joined::New) => {}
            Err(error) => {
                tracing::warn!(channel = self.key.destination.get(), %error, "agy steering custody held");
                return SteeringOffer::Held;
            }
        }
        let request = SteerRequest {
            header: self.header.clone(),
            epoch: self.epoch,
            key: self.key,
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
                            crate::services::hosted_launch::clear_epoch::admit_recorded(
                                self.key.destination.get(),
                                || submit.as_mut().poll(cx),
                            )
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
                match fence_steering(
                    &self.dir,
                    self.header.clone(),
                    self.epoch,
                    self.key,
                    message,
                )
                .await
                {
                    Ok(end) => {
                        observe_steering_at_barrier(
                            &self.dir,
                            &self.header,
                            self.key,
                            message,
                            self.epoch,
                            end,
                        )
                        .await
                    }
                    Err(error) => Err(error),
                }
            }
            Err(_) => Ok(false),
            result => result,
        };
        let offer = match result {
            Ok(true) if streams => self.judge(pool, message, STEERING_REPLY).await,
            Ok(true) => SteeringOffer::Joined,
            Ok(false) => self.withdraw(pool, message).await,
            Err(error) => {
                tracing::warn!(channel = self.key.destination.get(), %error, "agy steering prefix held");
                SteeringOffer::Held
            }
        };
        if offer == SteeringOffer::Joined && crate::domain::human_input::is_discord_key(message) {
            let provider = self.dialect.provider();
            let channel = self.key.destination;
            let write = move || record_joined(&provider, channel.get(), message);
            match tokio::task::spawn_blocking(write).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => tracing::warn!(%error, "joined input not recorded"),
                Err(error) => tracing::warn!(%error, "joined input record panicked"),
            }
        }
        offer
    }
}
