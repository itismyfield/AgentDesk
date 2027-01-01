use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use tokio::time::Instant;

use crate::services::chat::{ChannelId, SharedData};
use crate::services::turn_orchestrator::restart_operation::Operation;

type Key = (String, u64);
struct Held {
    since: Arc<Instant>,
    mode: bool,
    choice: Option<u64>,
    operation: Option<Operation>,
    next: Option<Arc<AtomicBool>>,
}
static ACTIVE: LazyLock<Mutex<HashMap<Key, Held>>> = LazyLock::new(Default::default);
use super::drive::WARN_AFTER as SLOW;
static COMPLETED: LazyLock<Mutex<HashMap<Operation, String>>> = LazyLock::new(Default::default);
static CHANGED: LazyLock<tokio::sync::Notify> = LazyLock::new(Default::default);

pub fn completed(operation: &Operation) -> Option<String> {
    COMPLETED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(operation)
        .cloned()
}

pub fn remember(operation: &Operation, response: String) {
    COMPLETED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(operation.clone())
        .or_insert(response);
}

#[cfg(any(test, feature = "test-support"))]
pub fn forget_for_tests(operation: &Operation) {
    COMPLETED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(operation);
}

pub async fn wait_completed(operation: &Operation) -> Option<String> {
    wait_for(operation, false).await
}

async fn wait_for(operation: &Operation, matching_only: bool) -> Option<String> {
    let key = (operation.namespace().into(), operation.channel());
    let mut observed = None;
    loop {
        let notified = CHANGED.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let active = {
            let active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(response) = completed(operation) {
                return Some(response);
            }
            let Some(current) = active.get(&key) else {
                return None;
            };
            if matching_only && current.operation.as_ref() != Some(operation) {
                return None;
            }
            let first = observed.get_or_insert_with(|| current.since.clone());
            Arc::ptr_eq(first, &current.since)
        };
        if !active {
            return None;
        }
        notified.await;
    }
}

pub struct BootRestore<'a>(&'a SharedData);

impl<'a> BootRestore<'a> {
    pub fn begin(shared: &'a SharedData) -> Self {
        shared
            .restart
            .restoring_inputs
            .store(true, std::sync::atomic::Ordering::Release);
        Self(shared)
    }
}
impl Drop for BootRestore<'_> {
    fn drop(&mut self) {
        self.0
            .restart
            .restoring_inputs
            .store(false, std::sync::atomic::Ordering::Release);
    }
}

pub struct Gate {
    key: Key,
    since: Arc<Instant>,
    shared: Arc<SharedData>,
    channel: ChannelId,
}

impl Gate {
    pub fn begin(shared: &Arc<SharedData>, channel: ChannelId, mode: bool) -> Result<Self, String> {
        shared.acquire_restart_gate(channel, mode, None, None)
    }

    fn owns(&self, held: &Held) -> bool {
        Arc::ptr_eq(&self.since, &held.since)
    }
}

impl SharedData {
    #[cfg(unix)]
    pub(in crate::services::chat) fn begin_mode_switch(
        self: &Arc<Self>,
        channel: ChannelId,
        id: &str,
        queued: bool,
    ) -> impl Future<Output = Result<(Gate, Operation), String>> + use<> {
        use crate::services::session_host::terminal_choice::SwitchInProgress;
        let operation = Operation::new(self.provider.as_str(), &self.token_hash, channel.get(), id);
        let gate = self.acquire_restart_gate(channel, true, None, operation.as_ref().ok().cloned());
        let turn = (queued && gate.is_err())
            .then(|| self.queue_mode_press(channel, operation.as_ref().ok()))
            .flatten();
        let idle = match turn {
            Some(_) => Ok(()),
            None => SwitchInProgress::check(channel.get()),
        };
        let shared = Arc::clone(self);
        async move {
            let operation = operation.map_err(|_| "전환 요청을 확인하지 못했어요.")?;
            if let Some(response) = completed(&operation) {
                return Err(response);
            }
            let gate = match gate {
                Ok(gate) => gate,
                Err(_) => {
                    let busy = || SwitchInProgress.to_string();
                    if let Some(previous) = wait_for(&operation, true).await {
                        return Err(previous);
                    }
                    let turn = turn.ok_or_else(busy)?;
                    if !shared.wait_mode_turn(channel, &turn).await {
                        return Err("나중에 고른 모드로 바꿀게요.".into());
                    }
                    shared
                        .acquire_restart_gate(channel, true, None, Some(operation.clone()))
                        .map_err(|_| busy())?
                }
            };
            idle.and_then(|_| SwitchInProgress::check(channel.get()))
                .map_err(|e| e.to_string())?;
            Ok((gate, operation))
        }
    }

    #[cfg(unix)]
    fn queue_mode_press(
        &self,
        channel: ChannelId,
        pressed: Option<&Operation>,
    ) -> Option<Arc<AtomicBool>> {
        let turn = Arc::new(AtomicBool::default());
        let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        let held = active
            .get_mut(&self.restart_key(channel))
            .filter(|held| held.operation.as_ref() != pressed)?;
        if let Some(earlier) = held.next.replace(turn.clone()) {
            earlier.store(true, Ordering::Release);
        }
        drop(active);
        CHANGED.notify_waiters();
        Some(turn)
    }

    #[cfg(unix)]
    async fn wait_mode_turn(&self, channel: ChannelId, turn: &Arc<AtomicBool>) -> bool {
        let key = self.restart_key(channel);
        loop {
            let notified = CHANGED.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if turn.load(Ordering::Acquire) {
                return false;
            }
            let waiting = {
                let active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
                let next = active.get(&key).and_then(|held| held.next.as_ref());
                next.is_some_and(|next| Arc::ptr_eq(next, turn))
            };
            if !waiting {
                return true;
            }
            notified.await;
        }
    }

    fn restart_key(&self, channel: ChannelId) -> Key {
        (
            format!("{}/{}", self.provider.as_str(), self.token_hash),
            channel.get(),
        )
    }

    fn acquire_restart_gate(
        self: &Arc<Self>,
        channel: ChannelId,
        mode: bool,
        choice: Option<u64>,
        operation: Option<Operation>,
    ) -> Result<Gate, String> {
        let _grant = mode.then(|| self.restart.input_grants.lock_grants());
        let key = self.restart_key(channel);
        let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(current) = active.get(&key)
            && !matches!((current.choice, choice), (Some(old), Some(new)) if new > old)
        {
            return Err("restart_busy".into());
        }
        let since = Arc::new(Instant::now());
        active.insert(
            key.clone(),
            Held {
                since: since.clone(),
                mode,
                choice,
                operation,
                next: None,
            },
        );
        Ok(Gate {
            key,
            since,
            shared: self.clone(),
            channel,
        })
    }

    #[cfg(unix)]
    pub(in crate::services::chat) async fn hold_opening_switch(
        self: &Arc<Self>,
        channel: ChannelId,
        id: &str,
        epoch: &crate::services::hosted_launch::clear_epoch::Epoch,
    ) -> Result<Option<Gate>, String> {
        if !epoch.starting() {
            return Ok(None);
        }
        let id = id.parse().map_err(|_| "전환 요청을 확인하지 못했어요.")?;
        let gate = self
            .acquire_restart_gate(channel, false, Some(id), None)
            .map_err(|_| "다른 요청을 처리하고 있어요.")?;
        let turn = self
            .mailbox(channel)
            .cancel_token()
            .await
            .map_err(|_| "현재 세션을 확인하지 못했어요.")?;
        epoch.wait_idle().await;
        let cancelled = "이전 전환 요청을 취소했어요.";
        if turn.is_some_and(|t| t.cancelled.load(std::sync::atomic::Ordering::Acquire)) {
            return Err(cancelled.into());
        }
        let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        let held = active
            .get_mut(&gate.key)
            .filter(|held| gate.owns(held))
            .ok_or(cancelled)?;
        held.choice = None;
        Ok(Some(gate))
    }
}

pub fn held(shared: &SharedData, channel: ChannelId) -> Option<(std::time::Duration, bool)> {
    let key = shared.restart_key(channel);
    let active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    let Held { since, mode, .. } = active.get(&key)?;
    let held = since.elapsed();
    if held > SLOW {
        tracing::warn!(
            channel_id = channel.get(),
            held_secs = held.as_secs(),
            "restart gate held long"
        );
    }
    Some((held, *mode))
}

impl Drop for Gate {
    fn drop(&mut self) {
        let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        if !active.get(&self.key).is_some_and(|held| self.owns(held)) {
            return;
        }
        active.remove(&self.key);
        drop(active);
        let held = self.since.elapsed();
        if held > SLOW {
            let (channel_id, held_secs) = (self.channel.get(), held.as_secs());
            tracing::warn!(
                channel_id,
                held_secs,
                "restart gate released after a long hold"
            );
        }
        CHANGED.notify_waiters();
        self.shared.owner_wake(self.channel);
    }
}

pub fn inflight(provider: &str, token: &str, channel: u64) -> bool {
    ACTIVE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(&(format!("{provider}/{token}"), channel))
}
