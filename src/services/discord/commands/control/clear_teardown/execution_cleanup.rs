use crate::services::cluster::intake_router_hook::owner_record::cleanup::{self, Record, Response};
use crate::services::discord::{self as discord, SharedData};
use crate::services::tui_o::ownership::execution::native_identity;
use poise::serenity_prelude::ChannelId;
use std::sync::Arc;

pub(in crate::services::discord) async fn run(shared: &Arc<SharedData>, row: &Record) -> Response {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedLookupKey, HostedRecord, load_hosted_execution_pg,
    };
    let Ok(channel) = row.raw_channel_id.parse::<u64>() else {
        return Response::NeedsOperator;
    };
    let channel_id = ChannelId::new(channel);
    let Some(native) = row.routing_cleanup.native.as_ref() else {
        return Response::NeedsOperator;
    };
    let Ok((owner, nonce)) = native_identity(native) else {
        return Response::NeedsOperator;
    };
    let Some(pool) = &shared.pg_pool else {
        return Response::Retry;
    };
    let observed = match load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(owner)).await {
        HostedLookup::Found(observed)
            if matches!(observed.record, HostedRecord::Known(ref known)
                if known.execution_nonce == nonce
                    && known.owner.owner_node == row.owner_instance_id
                    && known.owner.channel_id == row.raw_channel_id
                    && known.owner.provider == row.provider
                    && known.location.as_ref().is_none_or(|at| native["host"] == at.host)) =>
        {
            observed
        }
        HostedLookup::Found(_) => return Response::IdentityChanged,
        HostedLookup::Unknown(_) => return Response::Retry,
        _ => return Response::NeedsOperator,
    };
    let Ok(transition) = shared.session_transition_locks.acquire(channel_id).await else {
        return Response::Busy;
    };
    let mailbox = discord::mailbox_snapshot(shared, channel_id).await;
    if mailbox.cancel_token.is_some() || mailbox.pending_user_dispatch.is_some() {
        return Response::Busy;
    }
    #[cfg(unix)]
    {
        use crate::services::termination_audit::host_terminate::herdr_terminate::HerdrTerminateResult;
        use discord::herdr_terminate::{
            OperatorTerminate, TerminationResult, terminate_explicit_herdr,
        };
        let Ok(Some(fingerprint)) =
            crate::db::dispatched_sessions::hosted_execution::http_force::move_fingerprint(
                pool, &observed,
            )
            .await
        else {
            return Response::Retry;
        };
        if !cleanup::begin_end(pool, row).await.unwrap_or(false) {
            return Response::Retry;
        }
        drop(transition);
        let (answer, result) = tokio::sync::oneshot::channel();
        let finish_shared = shared.clone();
        let finish_row = row.clone();
        let request = OperatorTerminate {
            session_key: owner.into(),
            execution_nonce: nonce.into(),
        }
        .after_retire(move |exclusion| async move {
            let response =
                finish_herdr(&finish_shared, &finish_row, &exclusion, &fingerprint).await;
            let _ = answer.send(response);
            if response == Response::Ended {
                TerminationResult::Retired
            } else {
                TerminationResult::Indeterminate(format!("owner cleanup retained: {response:?}"))
            }
        });
        let terminated = terminate_explicit_herdr(request, shared.clone(), pool).await;
        #[cfg(test)]
        eprintln!("owner cleanup Herdr termination: {terminated:?}");
        if let Ok(response) = result.await {
            return response;
        }
        match terminated {
            TerminationResult::Disabled
            | TerminationResult::Refused(_)
            | TerminationResult::Close(
                HerdrTerminateResult::ConfirmationRequired | HerdrTerminateResult::Refused(_),
            ) => Response::NeedsOperator,
            _ => Response::Retry,
        }
    }
    #[cfg(not(unix))]
    {
        drop(transition);
        Response::NeedsOperator
    }
}

#[cfg(unix)]
async fn finish_herdr(
    shared: &Arc<SharedData>,
    row: &Record,
    exclusion: &discord::herdr_terminate::RetiredExclusion,
    fingerprint: &serde_json::Value,
) -> Response {
    use crate::db::dispatched_sessions::hosted_execution::{
        self, HostedLookup, HostedLookupKey, HostedRecord, HostedState,
    };
    let Some(binding) = &row.routing_cleanup.native else {
        return Response::NeedsOperator;
    };
    let (Ok((key, nonce)), Some(original)) = (native_identity(binding), exclusion.execution())
    else {
        return Response::NeedsOperator;
    };
    if exclusion.provider().as_str() != row.provider
        || shared.provider.as_str() != row.provider
        || exclusion.channel().get().to_string() != row.raw_channel_id
        || original.owner.owner_node != row.owner_instance_id
        || original.owner.discord_token_hash != shared.token_hash
        || original.execution_nonce != nonce
        || binding["endpoint"] != row.owner_instance_id
        || binding["root"] != crate::services::session_host::current_tmux_owner_marker()
        || crate::config::runtime_root()
            .is_none_or(|root| root.to_string_lossy() != original.owner.runtime_root)
    {
        return Response::IdentityChanged;
    }
    let Some(pool) = &shared.pg_pool else {
        return Response::Retry;
    };
    let mut expected = original.clone();
    expected.state = HostedState::Retired;
    let observed = match hosted_execution::load_hosted_execution_pg(
        pool,
        HostedLookupKey::SessionKey(key),
    )
    .await
    {
        HostedLookup::Found(current) if matches!(&current.record, HostedRecord::Known(record) if **record == expected) => {
            current
        }
        HostedLookup::Unknown(_) => return Response::Retry,
        _ => return Response::IdentityChanged,
    };
    if !crate::services::session_host::registry::prove(&observed)
        .await
        .is_ok_and(|proof| proof.ended)
    {
        return Response::Retry;
    }
    if crate::services::herdr_launch::runtime_marker::clear_for_move(&expected)
        .await
        .is_err()
    {
        return Response::Retry;
    }
    match cleanup::advance_with_end(pool, row.id, Some((row, &observed, fingerprint))).await {
        Ok(true) => Response::Ended,
        _ => Response::Retry,
    }
}

#[cfg(test)]
pub(crate) mod tests;
