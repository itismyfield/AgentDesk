use crate::domain::ids::ChannelId;
use crate::services::agy_acp::recorded_steering::cancel_recovered;
use crate::services::discord::{
    SharedData,
    agy_delivery::{LatePort, autonomous, boot_recovery, projection::AgyProjection, stop_screen},
    health::relay_state::lease::{DeliveryLeaseCell, LeaseToken},
};
use crate::services::provider::ProviderKind;
use crate::services::tui_o::writer::DeliveryLease;
use futures::Future;
use std::sync::Arc;
use std::time::Duration;

type ReplaySend = dyn Fn(
        crate::domain::ids::ChannelId,
        &'static str,
    ) -> crate::services::discord::shared_state::PortFuture<
        'static,
        Result<(), crate::services::discord::bot_runtime::Error>,
    > + Send
    + Sync;
type ReplayWake = dyn Fn(&Arc<SharedData>, u64) + Send + Sync;

#[derive(Clone)]
pub struct ReplayIo {
    pub send: Arc<ReplaySend>,
    pub wake: Arc<ReplayWake>,
}

pub async fn recover_channels<P: LatePort>(
    shared: &Arc<SharedData>,
    only: Option<u64>,
    connect: impl Future<Output = Option<P>> + Send,
) -> Vec<autonomous::Relay> {
    let (Some(root), Some(pool)) = (crate::config::runtime_root(), shared.pg_pool.as_ref()) else {
        return Vec::new();
    };
    let scope = boot_recovery::RecoveryScope {
        root: &root,
        pool,
        provider: &shared.provider,
        token_hash: &shared.token_hash,
    };
    let lease = ChannelLeases::from_shared(shared.clone());
    let projection = AgyProjection(shared.clone());
    boot_recovery::recover_pending(
        scope,
        only,
        connect,
        &lease,
        &projection,
        (
            |channel| observe_turn(shared, channel),
            |channel| shared.has_active_recorded_mailbox(channel),
        ),
        |channel| shared.try_agy_boot_host(channel).map(Some),
    )
    .await
}

impl SharedData {
    pub(in crate::services::discord) async fn cancel_restarted_agy(
        &self,
        channel: u64,
    ) -> Result<Option<bool>, String> {
        let Some(turn) = observe_turn(self, channel).await? else {
            let (Some(pool), Some(root)) = (self.pg_pool.as_ref(), crate::config::runtime_root())
            else {
                return Ok(None);
            };
            if self.provider == ProviderKind::Antigravity {
                return Ok(None);
            }
            let scope = boot_recovery::RecoveryScope {
                root: &root,
                pool,
                provider: &self.provider,
                token_hash: &self.token_hash,
            };
            return boot_recovery::stop_autonomous(&scope, channel).await;
        };
        if !turn.restarted {
            return Ok(Some(false));
        }
        if cancel_recovered(turn.lease.key, turn.execution) {
            return Ok(Some(true));
        }
        let (Some(pool), Some(node), Some(root)) = (
            self.pg_pool.as_ref(),
            crate::config::session_hosts::local_node(),
            crate::config::runtime_root(),
        ) else {
            return Err("agy recorded cancellation owner unavailable".into());
        };
        let stopped = stop_screen(pool, &self.token_hash, channel, turn.execution).await;
        if stopped.is_some() {
            return Ok(stopped);
        }
        adk_runtime::services::session_forwarding::acp_cancel::cancel_recovered_local(
            pool,
            (&self.token_hash, &node, &root),
            turn.lease.key.destination,
            (turn.execution, turn.lease.key.nonce),
            crate::services::queue::cancel_recorded_acp_mailbox,
        )
        .await
        .map(Some)
        .map_err(|error| error.to_string())
    }
}

pub async fn observe_turn(
    shared: &SharedData,
    channel: u64,
) -> Result<Option<boot_recovery::RecoveryTurn>, String> {
    use crate::services::discord::agy_delivery::unfinished;
    use uuid::Uuid;

    let root = crate::config::runtime_root().ok_or("agy runtime root is unavailable")?;
    let read = || async {
        let root = root.clone();
        tokio::task::spawn_blocking(move || unfinished(&root, channel))
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| format!("agy recorded custody unreadable: {error:?}"))
    };
    let before = read().await?;
    let snapshot = shared.active_recorded_mailbox(channel).await?;
    let open = read().await?;
    let parse = |value: Option<&str>| {
        value
            .and_then(|value| Uuid::parse_str(value).ok())
            .filter(|value| !value.is_nil())
    };
    if let Some(snapshot) = snapshot {
        let (id, nonce, token) = (|| {
            let token = snapshot.cancel_token?;
            let nonce = parse(snapshot.active_turn_nonce.as_deref())?;
            (parse(token.turn_nonce()) == Some(nonce)).then_some((
                snapshot.active_user_message_id?.get(),
                nonce,
                token,
            ))
        })()
        .ok_or("agy recorded mailbox turn changed")?;
        let turn = open
            .into_iter()
            .find(|turn| turn.lease.key.id.get() == id && turn.lease.key.nonce == nonce)
            .ok_or("agy active mailbox has no recorded custody")?;
        return Ok(Some(boot_recovery::RecoveryTurn {
            lease: turn.lease,
            execution: turn.execution,
            cancel: Some(token),
            restarted: false,
        }));
    }
    let mut unsealed = open
        .into_iter()
        .filter(|turn| !turn.sealed && before.contains(turn));
    let Some(turn) = unsealed.next() else {
        return Ok(None);
    };
    if unsealed.next().is_some() {
        return Err("agy recorded custody names more than one unsealed turn".into());
    }
    Ok(Some(boot_recovery::RecoveryTurn {
        lease: turn.lease,
        execution: turn.execution,
        cancel: None,
        restarted: true,
    }))
}

pub(in crate::services::discord) const O_LEASE_TTL: Duration = Duration::from_secs(180);

pub struct ChannelLeases {
    pub(crate) cell_for: Box<dyn Fn(ChannelId) -> Arc<DeliveryLeaseCell> + Send + Sync>,
}

impl ChannelLeases {
    pub fn from_shared(shared: Arc<SharedData>) -> Self {
        Self {
            cell_for: Box::new(move |channel| shared.delivery_lease(channel)),
        }
    }
}

pub struct OLeaseHold {
    cell: Arc<DeliveryLeaseCell>,
    token: LeaseToken,
}

impl Drop for OLeaseHold {
    fn drop(&mut self) {
        self.cell.release(self.token);
    }
}

impl DeliveryLease for ChannelLeases {
    type Held = OLeaseHold;

    fn try_acquire(&self, channel: u64, _serial: u64) -> Option<OLeaseHold> {
        let cell = (self.cell_for)(ChannelId::new(channel));
        let token = cell.acquire(O_LEASE_TTL)?;
        Some(OLeaseHold { cell, token })
    }
}
