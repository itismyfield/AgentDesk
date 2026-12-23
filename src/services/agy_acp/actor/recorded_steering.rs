use std::collections::HashMap;
use std::future::poll_fn;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};
use std::task::Poll;

use sqlx::PgPool;
use tokio::sync::{Mutex as TurnLock, MutexGuard, watch};

use crate::services::agy_acp::relay::{
    Header, SteerRequest, fence_steering, observe_steering_at_barrier, submit_steering,
};
use crate::services::agy_acp::steering::{Joined, join, owns_message, retract};
use crate::services::provider::{CancelToken, cancel_requested};
use crate::services::tui_o::{ownership, store::agy_delivery::TurnKey};

static ACTIVE: LazyLock<Mutex<HashMap<u64, Arc<Active>>>> = LazyLock::new(Default::default);

pub struct Active {
    key: TurnKey,
    header: Header,
    dir: PathBuf,
    epoch: u64,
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
        gateway: u64,
        cancel: Option<Arc<CancelToken>>,
    ) -> Self {
        let seat = Arc::new(Active {
            key,
            header: header.clone(),
            dir: dir.to_owned(),
            epoch,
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

    pub async fn offer(
        &self,
        pool: &PgPool,
        token: &str,
        message: u64,
        original: String,
    ) -> SteeringOffer {
        let open = self.open.lock().await;
        let gate = ownership::gate("antigravity");
        if !*open
            || !super::super::ENABLED.load(std::sync::atomic::Ordering::Relaxed)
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
        match join(pool, self.key, &self.header, token, message, &original).await {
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
        let result = poll_fn(|cx| {
            gate.admit(|epoch| {
                if epoch == self.gateway {
                    let mut poll = || submit.as_mut().poll(cx);
                    match &self.cancel {
                        Some(cancel) => cancel.with_live_admission(poll).unwrap_or_else(|| {
                            Poll::Ready(Err(std::io::Error::other("agy steering was cancelled")))
                        }),
                        None => poll(),
                    }
                } else {
                    Poll::Ready(Err(std::io::Error::other("agy steering gateway changed")))
                }
            })
            .unwrap_or_else(|| Poll::Ready(Err(std::io::Error::other("agy steering gateway held"))))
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
        match result {
            Ok(true) => SteeringOffer::Joined,
            Ok(false) => match retract(pool, self.key, &self.header, message).await {
                Ok(true) => SteeringOffer::Queue,
                Ok(false) | Err(_) => SteeringOffer::Held,
            },
            Err(error) => {
                tracing::warn!(channel = self.key.destination.get(), %error, "agy steering prefix held");
                SteeringOffer::Held
            }
        }
    }
}
