use super::*;
pub(in super::super) use crate::services::tui_o::writer::agy_delivery::boot_recovery::RecordedVerdict;
use crate::services::tui_o::writer::agy_delivery::boot_recovery::{self, RecordedTurn};

pub(in super::super) fn verdict(
    root: &Path,
    provider: &ProviderKind,
    row: &InflightTurnState,
) -> RecordedVerdict {
    boot_recovery::verdict(
        root,
        provider,
        RecordedTurn {
            channel_id: row.channel_id,
            turn_id: row
                .agy_recorded_output
                .then(|| row.effective_finalizer_turn_id()),
            turn_nonce: row.turn_nonce.as_deref(),
            execution_nonce: row.hosted_execution_nonce.as_deref(),
            recorded: row.agy_recorded_output,
        },
    )
}

pub(in super::super) fn keeps(
    root: &Path,
    provider: &ProviderKind,
    row: &InflightTurnState,
) -> bool {
    verdict(root, provider, row) != RecordedVerdict::Existing
}

pub(in crate::services::discord::inflight) fn mark_owed(
    path: &Path,
    provider: &ProviderKind,
    row: &InflightTurnState,
) -> Option<InflightTurnState> {
    let root = path.parent().and_then(Path::parent)?;
    if keeps(root, provider, row) {
        return None;
    }
    crate::services::discord::inflight::terminal_receipt_stamp::keep_owed_row_marked(path, row)
}

pub(in crate::services::discord) fn without_recorded(
    mut states: Vec<InflightTurnState>,
) -> Vec<InflightTurnState> {
    let Some(root) = inflight_runtime_root() else {
        return states;
    };
    states.retain(|row| {
        let provider = row.provider_kind();
        provider.is_none_or(|provider| !keeps(&root, &provider, row))
    });
    states
}

pub(super) async fn discover_before_reap(
    pool: Option<&sqlx::PgPool>,
    provider: &ProviderKind,
) -> Result<(), String> {
    let Some(root) = inflight_runtime_root() else {
        return Ok(());
    };
    boot_recovery::discover_before_reap(root, pool, provider).await
}

#[cfg(unix)]
pub async fn recover_pending(
    http: &std::sync::Arc<crate::services::discord::serenity::Http>,
    shared: &std::sync::Arc<crate::services::discord::SharedData>,
) {
    use crate::services::discord::outbound::o_writer_io::{
        ChannelLeases, GatewayPort, agy::AgyProjection,
    };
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
    let (Some(inflight_root), Some(root), Some(pool)) = (
        inflight_runtime_root(),
        crate::config::runtime_root(),
        shared.pg_pool.as_ref(),
    ) else {
        return;
    };
    let scope = RecoveryScope {
        inflight_root: &inflight_root,
        root: &root,
        pool,
        provider,
        token_hash: &shared.token_hash,
    };
    let connect = async {
        let Ok(Ok(bot)) =
            tokio::time::timeout(std::time::Duration::from_secs(5), http.get_current_user()).await
        else {
            return None;
        };
        Some(
            GatewayPort::new(http.clone(), bot.id.get()).with_owner_scope(
                crate::services::cluster::intake_router_hook::owner_record::output::Scope {
                    pool: pool.clone(),
                    provider: provider.as_str().to_owned(),
                },
            ),
        )
    };
    let lease = ChannelLeases::from_shared(shared.clone());
    let projection = AgyProjection(shared.clone());
    boot_recovery::recover_pending(scope, connect, &lease, &projection, |channel| {
        observe_turn(shared, channel)
    })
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
pub(in crate::services::discord) async fn observe_turn(
    shared: &crate::services::discord::SharedData,
    channel: u64,
) -> Result<Option<boot_recovery::RecoveryTurn>, String> {
    use crate::services::discord::serenity::ChannelId;
    use crate::services::tui_o::store::agy_delivery::{TurnKey, TurnLease};
    use std::num::NonZeroU64;
    use uuid::Uuid;

    let channel_id = ChannelId::from(NonZeroU64::new(channel).ok_or("agy destination is missing")?);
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
    let row = crate::services::discord::inflight::load_inflight_state_read_only_result(
        &ProviderKind::Antigravity,
        channel,
    )?;
    let active = snapshot.as_ref().is_some_and(|snapshot| {
        snapshot.cancel_token.is_some()
            || snapshot.active_turn_nonce.is_some()
            || snapshot.active_user_message_id.is_some()
    });
    let Some(row) = row.filter(|row| row.agy_recorded_output) else {
        return if active {
            Err("agy active mailbox has no matching recorded inflight".into())
        } else {
            Ok(None)
        };
    };
    if row.channel_id != channel || row.provider_kind() != Some(ProviderKind::Antigravity) {
        return Err("agy recorded turn identity changed".into());
    }
    let parse = |value: Option<&str>| {
        value
            .and_then(|value| Uuid::parse_str(value).ok())
            .filter(|value| !value.is_nil())
    };
    let key = TurnKey {
        destination: channel_id.into(),
        id: NonZeroU64::new(row.user_msg_id).ok_or("agy recorded original id is missing")?,
        nonce: parse(row.turn_nonce.as_deref()).ok_or("agy recorded turn nonce is missing")?,
    };
    let execution = parse(row.hosted_execution_nonce.as_deref())
        .ok_or("agy recorded execution nonce is missing")?;
    let cancel = if active {
        snapshot
            .and_then(|snapshot| {
                let token = snapshot.cancel_token?;
                (snapshot.active_user_message_id == Some(key.id.into())
                    && parse(snapshot.active_turn_nonce.as_deref()) == Some(key.nonce)
                    && parse(token.turn_nonce()) == Some(key.nonce))
                .then_some(token)
            })
            .ok_or("agy recorded mailbox turn changed")
            .map(Some)?
    } else {
        None
    };
    Ok(Some(boot_recovery::RecoveryTurn {
        lease: TurnLease {
            key,
            revision: NonZeroU64::MIN,
        },
        execution,
        cancel,
        restarted: !active
            && row.born_generation != 0
            && row.born_generation < shared.restart.current_generation,
    }))
}

#[cfg(test)]
mod handoff_tests {
    use super::*;

    #[tokio::test]
    async fn recorded_publish_handoff_does_not_restore_legacy_before_relay_exists() {
        let root = tempfile::tempdir().unwrap();
        let provider = ProviderKind::Antigravity;
        let mut row = InflightTurnState::new(
            provider.clone(),
            42,
            None,
            31,
            55,
            0,
            "original".into(),
            None,
            None,
            None,
            None,
            0,
        );
        boot_recovery::discover_before_reap(root.path().into(), None, &provider)
            .await
            .unwrap();
        assert_eq!(
            verdict(root.path(), &provider, &row),
            RecordedVerdict::Existing
        );

        row.agy_recorded_output = true;
        row.hosted_execution_nonce = Some(uuid::Uuid::new_v4().simple().to_string());
        assert_eq!(verdict(root.path(), &provider, &row), RecordedVerdict::Hold);
        row.hosted_execution_nonce = None;
        assert_eq!(verdict(root.path(), &provider, &row), RecordedVerdict::Hold);
        assert_eq!(
            verdict(root.path(), &ProviderKind::Claude, &row),
            RecordedVerdict::Existing
        );
    }
}
