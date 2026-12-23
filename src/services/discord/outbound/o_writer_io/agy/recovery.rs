use crate::services::discord::{SharedData, serenity::Http};
use crate::services::provider::ProviderKind;
use crate::services::tui_o::writer::agy_delivery::boot_recovery;
use std::sync::Arc;

pub(crate) fn wake_timer(http: &Arc<Http>, shared: &Arc<SharedData>, channel: u64) {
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
    use crate::services::discord::outbound::o_writer_io;
    use boot_recovery::RecoveryScope;

    let provider = &shared.provider;
    if *provider != ProviderKind::Antigravity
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
    let scope = RecoveryScope {
        root: &root,
        pool,
        provider,
        token_hash: &shared.token_hash,
    };
    let lease = o_writer_io::ChannelLeases::from_shared(shared.clone());
    let projection = o_writer_io::agy::AgyProjection(shared.clone());
    let connect = o_writer_io::GatewayPort::for_agy_boot(http, pool, provider.as_str());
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
    .await;
}

impl SharedData {
    pub(in crate::services::discord) async fn cancel_restarted_agy(
        &self,
        channel: u64,
    ) -> Result<Option<bool>, String> {
        let Some(turn) = observe_turn(self, channel).await? else {
            return Ok(None);
        };
        if !turn.restarted {
            return Ok(Some(false));
        }
        let (Some(pool), Some(node), Some(root)) = (
            self.pg_pool.as_ref(),
            crate::config::session_hosts::local_node(),
            crate::config::runtime_root(),
        ) else {
            return Err("agy recorded cancellation owner unavailable".into());
        };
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
    use crate::services::tui_o::writer::agy_delivery::unfinished;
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
