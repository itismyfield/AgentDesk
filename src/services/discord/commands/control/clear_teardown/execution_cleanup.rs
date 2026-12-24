//! End the stored incarnation under its local transition, without clear's queue mutations.
use crate::services::cluster::intake_router_hook::owner_record::cleanup::{self, Record, Response};
use crate::services::discord::{self as discord, SharedData};
use crate::services::session_host::{current_tmux_owner_marker, try_with_tmux_source_authority};
use crate::services::tui_prompt_dedupe::binding_context::{self, SpawnNonceMarker};
use poise::serenity_prelude::ChannelId;
use std::{future::Future, sync::Arc};
use tokio::sync::OwnedMutexGuard;

pub(in crate::services::discord) async fn run(shared: &Arc<SharedData>, row: &Record) -> Response {
    let end_shared = shared.clone();
    run_with(shared, row, move |owner, transition| async move {
        normal_end(&end_shared, row, &owner, transition).await
    })
    .await
}

async fn run_with<F, Fut>(shared: &Arc<SharedData>, row: &Record, end: F) -> Response
where
    F: FnOnce(String, OwnedMutexGuard<()>) -> Fut,
    Fut: Future<Output = Response>,
{
    let Ok(channel) = row.raw_channel_id.parse::<u64>() else {
        return Response::NeedsOperator;
    };
    let channel_id = ChannelId::new(channel);
    let Some(original) = row.routing_cleanup.native.as_ref() else {
        return Response::NeedsOperator;
    };
    let proven = if original["host"] == "herdr" {
        use crate::db::dispatched_sessions::hosted_execution::{
            HostedLookup, HostedLookupKey, HostedRecord, load_hosted_execution_pg,
        };
        let Some(pool) = &shared.pg_pool else {
            return Response::Retry;
        };
        let (Some(owner), Some(nonce)) = (
            original["owner"].as_str(),
            original["execution_nonce"].as_str(),
        ) else {
            return Response::NeedsOperator;
        };
        match load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(owner)).await {
            HostedLookup::Found(row) if matches!(row.record,HostedRecord::Known(ref known) if known.execution_nonce==nonce) => {
                true
            }
            HostedLookup::Found(_) => return Response::IdentityChanged,
            HostedLookup::Unknown(_) => return Response::Retry,
            _ => return Response::NeedsOperator,
        }
    } else {
        if original["host"] != "process" {
            return Response::NeedsOperator;
        }
        match validate_native(row, original) {
            Ok(()) => true,
            Err(Response::IdentityChanged)
                if original["owner"].as_str().is_some_and(|owner| {
                    binding_context::observe_spawn_nonce_marker(owner) == SpawnNonceMarker::Absent
                }) =>
            {
                false
            }
            Err(response) => return response,
        }
    };
    let Ok(transition) = shared.session_transition_locks.acquire(channel_id).await else {
        return if proven {
            Response::Busy
        } else {
            Response::Retry
        };
    };
    let mailbox = discord::mailbox_snapshot(shared, channel_id).await;
    if mailbox.cancel_token.is_some() || mailbox.pending_user_dispatch.is_some() {
        return if proven {
            Response::Busy
        } else {
            Response::Retry
        };
    }
    let Some(native) = row.routing_cleanup.native.as_ref() else {
        return Response::NeedsOperator;
    };
    let (Some(owner), Some(nonce)) = (native["owner"].as_str(), native["execution_nonce"].as_str())
    else {
        return Response::NeedsOperator;
    };
    if native["host"] == "herdr" {
        #[cfg(unix)]
        {
            use discord::herdr_terminate::{
                OperatorTerminate, TerminationResult, terminate_explicit_herdr,
            };
            let Some(pool) = &shared.pg_pool else {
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
                let response = finish_herdr(&finish_shared, &finish_row, &exclusion).await;
                let _ = answer.send(response);
                if response == Response::Ended {
                    TerminationResult::Retired
                } else {
                    TerminationResult::Indeterminate(format!(
                        "owner cleanup retained: {response:?}"
                    ))
                }
            });
            let terminated = terminate_explicit_herdr(request, shared.clone(), pool).await;
            #[cfg(test)]
            eprintln!("owner cleanup Herdr termination: {terminated:?}");
            if let Ok(response) = result.await {
                return response;
            }
            return match terminated {
                TerminationResult::Retired => Response::Retry,
                TerminationResult::Disabled | TerminationResult::Refused(_) => {
                    Response::NeedsOperator
                }
                TerminationResult::Close(crate::services::termination_audit::host_terminate::herdr_terminate::HerdrTerminateResult::ConfirmationRequired | crate::services::termination_audit::host_terminate::herdr_terminate::HerdrTerminateResult::Refused(_)) => Response::NeedsOperator,
                _ => Response::Retry,
            };
        }
        #[cfg(not(unix))]
        {
            return Response::NeedsOperator;
        }
    }
    if native["host"] != "process" {
        return Response::NeedsOperator;
    }
    if native["root"] != current_tmux_owner_marker() || native["endpoint"] != row.owner_instance_id
    {
        return Response::IdentityChanged;
    }
    match binding_context::observe_spawn_nonce_marker(owner) {
        SpawnNonceMarker::Known(current) if current != nonce => {
            return Response::IdentityChanged;
        }
        SpawnNonceMarker::Unreadable => return Response::Retry,
        SpawnNonceMarker::Absent => {
            #[cfg(unix)]
            {
                return if crate::services::session_backend::process_session_pid(owner).is_none() {
                    Response::Ended
                } else {
                    Response::IdentityChanged
                };
            }
            #[cfg(not(unix))]
            {
                return Response::NeedsOperator;
            }
        }
        _ => {}
    }
    if let Err(response) = validate_native(row, native) {
        return response;
    }
    if super::super::managed_reset::verified_codex_reset_refusal_for_target(
        shared,
        &shared.provider,
        channel_id,
        Some(owner),
    )
    .await
    .is_some()
    {
        return Response::NeedsOperator;
    }
    let Some(pool) = &shared.pg_pool else {
        return Response::Retry;
    };
    if !cleanup::begin_end(pool, row).await.unwrap_or(false) {
        return Response::Retry;
    }
    end(owner.into(), transition).await
}

#[cfg(unix)]
async fn finish_herdr(
    shared: &Arc<SharedData>,
    row: &Record,
    exclusion: &discord::herdr_terminate::RetiredExclusion,
) -> Response {
    use crate::db::dispatched_sessions::hosted_execution::{
        self, HostedLookup, HostedLookupKey, HostedRecord, HostedState,
    };
    let Some(binding) = &row.routing_cleanup.native else {
        return Response::NeedsOperator;
    };
    let (Some(key), Some(nonce), Some(original)) = (
        binding["owner"].as_str(),
        binding["execution_nonce"].as_str(),
        exclusion.execution(),
    ) else {
        return Response::NeedsOperator;
    };
    if exclusion.provider().as_str() != row.provider
        || shared.provider.as_str() != row.provider
        || exclusion.channel().get().to_string() != row.raw_channel_id
        || original.owner.owner_node != row.owner_instance_id
        || original.owner.discord_token_hash != shared.token_hash
        || original.execution_nonce != nonce
        || binding["endpoint"] != row.owner_instance_id
        || binding["root"] != current_tmux_owner_marker()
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
    match hosted_execution::load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(key)).await {
        HostedLookup::Found(current) if matches!(current.record, HostedRecord::Known(ref record) if **record == expected) =>
            {}
        HostedLookup::Unknown(_) => return Response::Retry,
        _ => return Response::IdentityChanged,
    }
    Response::Ended
}

async fn normal_end(
    shared: &Arc<SharedData>,
    row: &Record,
    owner: &str,
    transition: OwnedMutexGuard<()>,
) -> Response {
    let transition = Some(transition);
    #[cfg(unix)]
    let fence =
        match crate::services::tmux_common::runtime_hint_fence::RuntimeHintFence::try_acquire(owner)
        {
            Ok(Some(fence)) => fence,
            Ok(None) | Err(_) => return Response::Retry,
        };
    let ended = try_with_tmux_source_authority(owner, |authority| {
        #[cfg(unix)]
        fence.validate(owner).map_err(|_| Response::Retry)?;
        let validation = validate_native(
            row,
            row.routing_cleanup
                .native
                .as_ref()
                .ok_or(Response::NeedsOperator)?,
        );
        validation?;
        let removed = super::super::managed_reset::end_process(authority.session());
        if !removed && crate::services::session_backend::process_session_pid(owner).is_none() {
            crate::services::tmux_common::cleanup_session_temp_files_under_source_authority(
                authority,
                owner,
                #[cfg(unix)]
                &fence,
            )
            .map_err(|_| Response::Retry)?;
        }
        Ok(())
    });
    match ended {
        Some(Ok(())) => (),
        Some(Err(response)) => return response,
        None => return Response::Retry,
    };
    #[cfg(unix)]
    drop(fence);
    let channel = ChannelId::new(row.raw_channel_id.parse().unwrap());
    if let Some(session) = shared.core.lock().await.sessions.get_mut(&channel) {
        session.clear_provider_session();
    }
    drop(transition);
    Response::Ended
}

#[cfg(test)]
pub(crate) mod tests;

fn validate_native(row: &Record, native: &serde_json::Value) -> Result<(), Response> {
    use crate::services::tui_o::ownership::execution::{NativeRefFailure, validate_local};
    let channel = row
        .raw_channel_id
        .parse()
        .map_err(|_| Response::NeedsOperator)?;
    validate_local(&row.provider, channel, &row.owner_instance_id, native).map_err(|error| {
        match error {
            NativeRefFailure::Malformed => Response::NeedsOperator,
            NativeRefFailure::Unavailable => Response::Retry,
            NativeRefFailure::Changed => Response::IdentityChanged,
        }
    })
}
