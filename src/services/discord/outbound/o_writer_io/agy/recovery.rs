#[cfg(unix)]
use crate::services::provider::ProviderKind;
#[cfg(unix)]
use crate::services::tui_o::writer::agy_delivery::boot_recovery;

#[cfg(unix)]
pub async fn recover_pending(
    http: &std::sync::Arc<crate::services::discord::serenity::Http>,
    shared: &std::sync::Arc<crate::services::discord::SharedData>,
) {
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
        connect,
        &lease,
        &projection,
        |channel| observe_turn(shared, channel),
        |channel| shared.try_agy_boot_host(channel).map(Some),
    )
    .await;
}

#[cfg(unix)]
pub(in crate::services::discord) async fn cancel_restarted(
    shared: &crate::services::discord::SharedData,
    channel: u64,
) -> Result<Option<bool>, String> {
    let Some(turn) = observe_turn(shared, channel).await? else {
        return Ok(None);
    };
    if !turn.restarted {
        return Ok(Some(false));
    }
    let (Some(pool), Some(node), Some(root)) = (
        shared.pg_pool.as_ref(),
        crate::config::session_hosts::local_node(),
        crate::config::runtime_root(),
    ) else {
        return Err("agy recorded cancellation owner unavailable".into());
    };
    adk_runtime::services::session_forwarding::acp_cancel::cancel_recovered_local(
        pool,
        (&shared.token_hash, &node, &root),
        turn.lease.key.destination,
        (turn.execution, turn.lease.key.nonce),
        crate::services::queue::cancel_recorded_acp_mailbox,
    )
    .await
    .map(Some)
    .map_err(|error| error.to_string())
}

#[cfg(unix)]
pub async fn observe_turn(
    shared: &crate::services::discord::SharedData,
    channel: u64,
) -> Result<Option<boot_recovery::RecoveryTurn>, String> {
    use crate::services::discord::serenity::ChannelId;
    use crate::services::tui_o::writer::agy_delivery::unfinished;
    use std::num::NonZeroU64;
    use uuid::Uuid;

    let channel_id = ChannelId::from(NonZeroU64::new(channel).ok_or("agy destination is missing")?);
    let root = crate::config::runtime_root().ok_or("agy runtime root is unavailable")?;
    let read = || async {
        let root = root.clone();
        tokio::task::spawn_blocking(move || unfinished(&root, channel))
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| format!("agy recorded custody unreadable: {error:?}"))
    };
    let before = read().await?;
    let mailbox = shared.mailbox_peek(channel_id);
    let snapshot = match &mailbox {
        Some(mailbox) => Some(
            tokio::time::timeout(std::time::Duration::from_secs(2), mailbox.try_snapshot())
                .await
                .map_err(|_| "agy mailbox observation timed out")?
                .map_err(|_| "agy mailbox is unreachable")?,
        ),
        None => None,
    };
    let same_actor = match (mailbox, shared.mailbox_peek(channel_id)) {
        (Some(before), Some(current)) => before.same_actor(&current),
        (None, None) => true,
        _ => false,
    };
    if !same_actor {
        return Err("agy recorded mailbox changed during recovery".into());
    }
    let open = read().await?;
    let parse = |value: Option<&str>| {
        value
            .and_then(|value| Uuid::parse_str(value).ok())
            .filter(|value| !value.is_nil())
    };
    let active = snapshot.as_ref().is_some_and(|snapshot| {
        snapshot.cancel_token.is_some()
            || snapshot.active_turn_nonce.is_some()
            || snapshot.active_user_message_id.is_some()
    });
    if active {
        let (id, nonce, token) = snapshot
            .and_then(|snapshot| {
                let token = snapshot.cancel_token?;
                let nonce = parse(snapshot.active_turn_nonce.as_deref())?;
                (parse(token.turn_nonce()) == Some(nonce)).then_some((
                    snapshot.active_user_message_id?.get(),
                    nonce,
                    token,
                ))
            })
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
