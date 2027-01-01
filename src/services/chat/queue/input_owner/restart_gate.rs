use std::collections::HashMap;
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
}
static ACTIVE: LazyLock<Mutex<HashMap<Key, Held>>> = LazyLock::new(Default::default);
use super::drive::WARN_AFTER as SLOW;
static COMPLETED: LazyLock<Mutex<HashMap<Operation, String>>> = LazyLock::new(Default::default);
static CHANGED: LazyLock<tokio::sync::Notify> = LazyLock::new(Default::default);
#[cfg(unix)]
static PRESSED: LazyLock<Mutex<HashMap<Key, Arc<()>>>> = LazyLock::new(Default::default);

#[cfg(unix)]
pub struct Press {
    key: Key,
    turn: Arc<()>,
}

#[cfg(unix)]
impl Press {
    fn latest(&self) -> bool {
        let pressed = PRESSED.lock().unwrap_or_else(|e| e.into_inner());
        pressed
            .get(&self.key)
            .is_some_and(|turn| Arc::ptr_eq(turn, &self.turn))
    }
}

#[cfg(unix)]
impl Drop for Press {
    fn drop(&mut self) {
        let mut pressed = PRESSED.lock().unwrap_or_else(|e| e.into_inner());
        if pressed
            .get(&self.key)
            .is_some_and(|turn| Arc::ptr_eq(turn, &self.turn))
        {
            pressed.remove(&self.key);
        }
    }
}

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
    ) -> impl Future<Output = Result<(Gate, Operation), String>> + use<> {
        use crate::services::session_host::terminal_choice::SwitchInProgress;
        let operation = Operation::new(self.provider.as_str(), &self.token_hash, channel.get(), id);
        let gate = self.acquire_restart_gate(channel, true, None, operation.as_ref().ok().cloned());
        let idle = SwitchInProgress::check(channel.get());
        async move {
            let operation = operation.map_err(|_| "전환 요청을 확인하지 못했어요.")?;
            if let Some(response) = completed(&operation) {
                return Err(response);
            }
            let Ok(gate) = gate else {
                let previous = wait_for(&operation, true).await;
                return Err(previous.unwrap_or_else(|| SwitchInProgress.to_string()));
            };
            idle.and_then(|_| SwitchInProgress::check(channel.get()))
                .map_err(|e| e.to_string())?;
            Ok((gate, operation))
        }
    }

    #[cfg(unix)]
    pub(in crate::services::chat) fn press_mode(&self, channel: ChannelId) -> Press {
        let (key, turn) = (self.restart_key(channel), Arc::new(()));
        let mut pressed = PRESSED.lock().unwrap_or_else(|e| e.into_inner());
        pressed.insert(key.clone(), turn.clone());
        drop(pressed);
        CHANGED.notify_waiters();
        Press { key, turn }
    }

    #[cfg(unix)]
    pub(in crate::services::chat) async fn latest_mode_switch(
        self: &Arc<Self>,
        channel: ChannelId,
        id: &str,
        press: &Press,
    ) -> Result<(Gate, Operation), String> {
        loop {
            let notified = CHANGED.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !press.latest() {
                return Err("나중에 고른 모드로 바꿀게요.".into());
            }
            if !inflight(self.provider.as_str(), &self.token_hash, channel.get()) {
                return self.begin_mode_switch(channel, id).await;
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
