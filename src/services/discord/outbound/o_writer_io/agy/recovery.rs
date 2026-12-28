use crate::services::agy_acp::{CLAUDE_CLI, dialect::Dialect, recorded_steering::cancel_recovered};
use crate::services::discord::{SharedData, outbound::o_writer_io, serenity::Http};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::{
    discord::agy_delivery::{LatePort, autonomous, boot_recovery, stop_screen},
    tui_o::cutover::{intake_route::relay_gate, with_boot_channels},
};
use adk_runtime::services::claude_command::ClaudeBinary;
use futures::{Future, FutureExt};
use std::sync::Arc;

pub fn wake_timer(http: &Arc<Http>, shared: &Arc<SharedData>, channel: u64) {
    if shared.restart.timer_woken.insert(channel, true).is_some() {
        return;
    }
    let (http, shared) = (http.clone(), shared.clone());
    tokio::spawn(async move {
        let woken = &shared.restart.timer_woken;
        while woken
            .remove_if_mut(&channel, |_, pending| !std::mem::take(pending))
            .is_none()
        {
            recover_pending(&http, &shared, Some(channel)).await;
        }
    });
}

pub async fn recover_pending(http: &Arc<Http>, shared: &Arc<SharedData>, only: Option<u64>) {
    let provider = &shared.provider;
    CLAUDE_CLI.get_or_init(|| || ClaudeBinary::resolve().map(|(_, resolution)| resolution));
    if Dialect::named(provider.as_str()).is_none()
        || !shared
            .restart
            .reconcile_done
            .load(std::sync::atomic::Ordering::Acquire)
    {
        return;
    }
    let (Some(root), Some(pool)) = (crate::config::runtime_root(), shared.pg_pool.as_ref()) else {
        return;
    };
    let connect = o_writer_io::GatewayPort::for_agy_boot(http, pool, provider.as_str()).shared();
    for relay in recover_channels(shared, only, connect.clone()).await {
        let channel = relay.1.destination;
        let gate = with_boot_channels(|boot| relay_gate(boot?, provider.as_str(), channel));
        let Some(gate) = gate.filter(|_| !autonomous::watched(channel, relay.1.execution_nonce))
        else {
            continue;
        };
        let Some(port) = connect.clone().await else {
            return;
        };
        let lease = o_writer_io::ChannelLeases::from_shared(shared.clone());
        let projection = o_writer_io::agy::AgyProjection(shared.clone());
        autonomous::watch(root.clone(), relay, gate, (port, lease, projection));
    }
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
    let lease = o_writer_io::ChannelLeases::from_shared(shared.clone());
    let projection = o_writer_io::agy::AgyProjection(shared.clone());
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

pub async fn adopt_restarted_turns(
    shared: &Arc<SharedData>,
    resume: Option<&Arc<Http>>,
) -> Vec<u64> {
    use crate::services::discord::{
        bot_runtime::increment_global_active, mailbox_clear_recovery_marker, serenity,
        task_supervisor,
    };
    use serenity::{ChannelId, UserId};

    if Dialect::named(shared.provider.as_str()).is_none() {
        return Vec::new();
    }
    let (Some(root), Some(pool)) = (crate::config::runtime_root(), shared.pg_pool.as_ref()) else {
        return Vec::new();
    };
    let scope = boot_recovery::RecoveryScope {
        root: &root,
        pool,
        provider: &shared.provider,
        token_hash: &shared.token_hash,
    };
    let executions = match boot_recovery::bound_executions(&scope).await {
        Ok(executions) => executions,
        Err(error) => {
            tracing::warn!(%error, "agy restarted turns could not be read");
            return Vec::new();
        }
    };
    let mut adopted = Vec::new();
    let owner = UserId::new(shared.settings.read().await.owner_user_id.unwrap_or(1));
    for (channel, execution) in executions {
        let turn = match observe_turn(shared, channel).await {
            Ok(Some(turn)) if turn.restarted && turn.execution == execution => turn,
            Ok(_) => continue,
            Err(error) => {
                tracing::warn!(channel, %error, "agy restarted turn could not be adopted");
                continue;
            }
        };
        let key = turn.lease.key;
        let cancel = CancelToken::from_persisted_turn_nonce(Some(key.nonce.to_string()));
        let channel = ChannelId::from(key.destination);
        let id = Some(key.id.into());
        let kickoff = shared
            .mailboxes
            .with_current_mailbox(channel, |mailbox| async move {
                mailbox.recovery_kickoff(Arc::new(cancel), owner, id).await
            })
            .await;
        if kickoff.activated_turn() {
            increment_global_active(shared, "agy_restarted_turn");
            mailbox_clear_recovery_marker(shared, channel).await;
            adopted.push(channel.get());
        }
    }
    let Some(http) = resume else {
        return adopted;
    };
    for channel in adopted.iter().copied() {
        let (http, shared) = (http.clone(), shared.clone());
        task_supervisor::spawn_observed("agy_resume_adopted_turn", async move {
            let Some(pool) = shared.pg_pool.as_ref() else {
                return;
            };
            let provider = shared.provider.as_str();
            let connect = o_writer_io::GatewayPort::for_agy_boot(&http, pool, provider);
            recover_channels(&shared, Some(channel), connect).await;
        });
    }
    adopted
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
