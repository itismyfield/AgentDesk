use super::*;
use crate::services::discord::routine_presentation::process_thread_policy_kind;
use crate::services::tui_o::cutover;
use crate::services::turn_host::TurnHost;

pub(super) enum Publication {
    General,
    Selected(u64),
}

pub(super) async fn authorize(
    request: &replay_start::Request<'_>,
    discord_parent: Option<u64>,
) -> Result<Option<Publication>, HeadlessTurnStartError> {
    let metadata = request.metadata;
    if request.source != Some("routine")
        || !routine_metadata::routine_process_turn(metadata)
        || metadata_silent_flag(metadata)
        || request.dm_hint == Some(true)
    {
        return Ok(None);
    }
    let Some(metadata) = metadata.filter(|value| !value["discord_thread_id"].is_null()) else {
        return Ok(None);
    };
    let refuse = || HeadlessTurnStartError::Conflict("routine result thread output is held".into());
    let channel = request.channel.get().to_string();
    if metadata["discord_thread_id"].as_str() != Some(channel.as_str()) {
        return Err(refuse());
    }
    let hint = metadata_parent_channel_id(Some(metadata)).map(|parent| parent.get());
    let parent = discord_parent
        .filter(|parent| Some(*parent) == hint)
        .ok_or_else(refuse)?;
    let kind = process_thread_policy_kind(request.provider.as_str()).ok_or_else(refuse)?;
    let selected = cutover::with_boot_channels(|snapshot| {
        snapshot.map(|snapshot| snapshot.channels().contains(&parent))
    })
    .ok_or_else(refuse)?;
    let pool = request.shared.pg_pool.as_ref().ok_or_else(refuse)?;
    let run_id = metadata["routine_run_id"].as_str().ok_or_else(refuse)?;
    let routine_id = metadata["routine_id"].as_str().ok_or_else(refuse)?;
    let owns = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM routine_runs
         WHERE id = $1 AND turn_id = $2 AND action = 'agent' AND status = 'running'
           AND result_json->>'provider' = $3 AND result_json->>'channel_id' = $4
           AND result_json->>'discord_thread_id' = $4 AND result_json->>'parent_channel_id' = $5
           AND result_json->>'execution_mode' = 'process' AND routine_id = $6)",
    )
    .bind(run_id)
    .bind(request.reservation.turn_id(request.channel))
    .bind(request.provider.as_str())
    .bind(channel)
    .bind(parent.to_string())
    .bind(routine_id)
    .fetch_one(pool)
    .await
    .map_err(|err| HeadlessTurnStartError::Internal(err.to_string()))?;
    if !owns {
        return Err(refuse());
    }
    if selected {
        cutover::resolve_process_thread(request.channel.get(), parent, kind)
            .await
            .map_err(|error| HeadlessTurnStartError::Conflict(error.to_string()))?;
        Ok(Some(Publication::Selected(parent)))
    } else {
        Ok(Some(Publication::General))
    }
}

pub(super) async fn pin(
    request: &replay_start::Request<'_>,
    publication: Option<Publication>,
    (host, tmux): (&TurnHost, Option<&str>),
    state: &mut InflightTurnState,
    token: &Arc<CancelToken>,
) -> Result<(), HeadlessTurnStartError> {
    let Some(publication) = publication else {
        return Ok(());
    };
    if matches!(host, TurnHost::Tmux) && tmux.is_none() {
        match publication {
            Publication::General => {
                state.routine_presentation.include_in_conversation();
                return Ok(());
            }
            Publication::Selected(parent) if state.pin_process_thread(parent).is_ok() => {
                return Ok(());
            }
            Publication::Selected(_) => {}
        }
    }
    unwind_unstarted_turn(request.shared, request.channel, token).await;
    Err(HeadlessTurnStartError::Conflict(
        "routine result thread no longer has a direct process turn".into(),
    ))
}
