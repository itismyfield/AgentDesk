use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use tokio::time::Instant;

#[cfg(unix)]
use crate::services::chat::runtime_store::channel_prefs::choose_next;
use crate::services::chat::{ChannelId, SharedData};
#[cfg(unix)]
use crate::services::session_host::terminal_choice::Mode;
use crate::services::turn_orchestrator::restart_operation::Operation;

type Key = (String, u64);
struct Press {
    since: Arc<Instant>,
    operation: Option<Operation>,
    order: u64,
    accepted: bool,
}
struct Held {
    owner: Press,
    mode: bool,
    choice: Option<u64>,
    waiting: Vec<Press>,
}
impl Held {
    fn presses(&self) -> impl Iterator<Item = &Press> {
        std::iter::once(&self.owner).chain(&self.waiting)
    }
}
#[cfg(unix)]
const LATER: &str = "나중에 고른 모드로 바꿀게요.";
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
            if matching_only {
                current
                    .presses()
                    .any(|press| press.operation.as_ref() == Some(operation))
            } else {
                let since = &current.owner.since;
                Arc::ptr_eq(observed.get_or_insert_with(|| since.clone()), since)
            }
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
        shared.acquire_restart_gate(channel, mode, None)
    }

    fn owns(&self, held: &Held) -> bool {
        Arc::ptr_eq(&self.since, &held.owner.since)
    }

    #[cfg(unix)]
    async fn take_turn(&self, next: Option<(Mode, bool)>) -> bool {
        loop {
            let notified = CHANGED.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let newly = {
                let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
                let Some(held) = active.get_mut(&self.key) else {
                    return false;
                };
                let owns = self.owns(held);
                let mine = std::iter::once(&mut held.owner)
                    .chain(&mut held.waiting)
                    .find(|press| Arc::ptr_eq(&press.since, &self.since));
                let Some(mine) = mine else {
                    return false;
                };
                let newly = !std::mem::replace(&mut mine.accepted, true);
                let order = mine.order;
                held.waiting.retain(|press| press.order >= order);
                if owns {
                    CHANGED.notify_waiters();
                    return true;
                }
                newly.then_some(order)
            };
            if let Some(order) = newly {
                CHANGED.notify_waiters();
                if let Some((pool, next)) = self.shared.pg_pool.as_ref().zip(next)
                    && let Err(error) = choose_next(pool, self.channel.get(), order, next).await
                {
                    tracing::warn!(channel_id = self.channel.get(), %error, "the next mode is not saved");
                }
                continue;
            }
            notified.await;
        }
    }
}

impl SharedData {
    #[cfg(unix)]
    pub(in crate::services::chat) fn begin_mode_switch(
        self: &Arc<Self>,
        channel: ChannelId,
        id: &str,
        next: Option<(Mode, bool)>,
    ) -> impl Future<Output = Result<(Gate, Operation), String>> + use<> {
        use crate::services::session_host::terminal_choice::SwitchInProgress;
        let operation = Operation::new(self.provider.as_str(), &self.token_hash, channel.get(), id);
        let idle = SwitchInProgress::check(channel.get());
        let order = id.parse().unwrap_or_default();
        let gate = match &operation {
            Ok(operation) if completed(operation).is_none() => {
                self.press_mode(channel, operation, order, next.is_some())
            }
            _ => Err(SwitchInProgress.to_string()),
        };
        async move {
            let operation = operation.map_err(|_| "전환 요청을 확인하지 못했어요.")?;
            if let Some(response) = completed(&operation) {
                return Err(response);
            }
            let (gate, waits) = match gate {
                Ok(gate) => gate,
                Err(why) => return Err(wait_for(&operation, true).await.unwrap_or(why)),
            };
            if !gate.take_turn(next).await {
                return Err(LATER.into());
            }
            if !waits {
                idle.map_err(|e| e.to_string())?;
            }
            SwitchInProgress::check(channel.get()).map_err(|e| e.to_string())?;
            Ok((gate, operation))
        }
    }

    #[cfg(unix)]
    fn press_mode(
        self: &Arc<Self>,
        channel: ChannelId,
        operation: &Operation,
        order: u64,
        queued: bool,
    ) -> Result<(Gate, bool), String> {
        use crate::services::session_host::terminal_choice::SwitchInProgress;
        let press = Press {
            since: Arc::new(Instant::now()),
            operation: Some(operation.clone()),
            order,
            accepted: false,
        };
        let gate = self.gate(channel, &press);
        let _grant = self.restart.input_grants.lock_grants();
        let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(held) = active.get_mut(&gate.key) else {
            let held = Held {
                owner: press,
                mode: true,
                choice: None,
                waiting: Vec::new(),
            };
            active.insert(gate.key.clone(), held);
            drop(active);
            return Ok((gate, false));
        };
        let refused = if !queued || held.presses().any(|it| it.operation == press.operation) {
            Some(SwitchInProgress.to_string())
        } else {
            let late = held.presses().any(|it| it.accepted && it.order > order);
            late.then(|| LATER.to_owned())
        };
        if refused.is_none() {
            held.waiting.push(press);
        }
        drop(active);
        refused.map_or(Ok((gate, true)), Err)
    }

    fn gate(self: &Arc<Self>, channel: ChannelId, press: &Press) -> Gate {
        Gate {
            key: self.restart_key(channel),
            since: press.since.clone(),
            shared: self.clone(),
            channel,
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
    ) -> Result<Gate, String> {
        let _grant = mode.then(|| self.restart.input_grants.lock_grants());
        let owner = Press {
            since: Arc::new(Instant::now()),
            operation: None,
            order: 0,
            accepted: true,
        };
        let gate = self.gate(channel, &owner);
        let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(current) = active.get(&gate.key)
            && !matches!((current.choice, choice), (Some(old), Some(new)) if new > old)
        {
            drop(active);
            return Err("restart_busy".into());
        }
        let waiting = active.remove(&gate.key).map(|held| held.waiting);
        let held = Held {
            owner,
            mode,
            choice,
            waiting: waiting.unwrap_or_default(),
        };
        active.insert(gate.key.clone(), held);
        drop(active);
        Ok(gate)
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
            .acquire_restart_gate(channel, false, Some(id))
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
    let Held { owner, mode, .. } = active.get(&key)?;
    let held = owner.since.elapsed();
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
        let Some(held) = active.get_mut(&self.key) else {
            return;
        };
        if !self.owns(held) {
            (held.waiting).retain(|press| !Arc::ptr_eq(&press.since, &self.since));
            drop(active);
            CHANGED.notify_waiters();
            return;
        }
        let latest = (0..held.waiting.len()).max_by_key(|at| held.waiting[*at].order);
        let handed = latest.map(|at| held.waiting.swap_remove(at));
        let released = handed.is_none();
        match handed {
            Some(next) => (held.owner, held.mode, held.choice) = (next, true, None),
            None => drop(active.remove(&self.key)),
        }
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
        if released {
            self.shared.owner_wake(self.channel);
        }
    }
}

pub fn inflight(provider: &str, token: &str, channel: u64) -> bool {
    ACTIVE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(&(format!("{provider}/{token}"), channel))
}
