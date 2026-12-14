use super::*;
use crate::services::cluster::attachment_transfer::uploads::PendingUploads;

#[cfg(unix)]
pub(super) use super::agy_recorded::scope_admission;
#[cfg(not(unix))]
pub(super) use std::convert::identity as scope_admission;

/// Refuses a turn on a Herdr-configured channel before it resets, reconciles or clears anything;
/// `Err` when its input has no session to go back to, so the caller fails the request instead.
/// A queued drain's refusal hands its uploads back so the queue owner restores the whole input.
pub(super) async fn admitted_owner_uploads(
    http: &Arc<serenity::http::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    (channel_id, original_channel_id, queued_drain): (ChannelId, ChannelId, bool),
    owner: Option<&super::super::OwnerTurn>,
    (uploads, was_cleared): (PendingUploads, Option<bool>),
) -> Result<Option<PendingUploads>, Error> {
    #[cfg(unix)]
    let recorded =
        super::agy_recorded::allows_provider_unsupported(shared, provider, channel_id, owner);
    let session_key = || build_adk_session_key(shared, channel_id, provider, None);
    let pool = shared.pg_pool.as_ref();
    let judged = crate::services::turn_host::intake_refusal_before_turn(
        pool,
        provider,
        channel_id.get(),
        session_key,
    );
    let Some(refusal) = judged.await else {
        return Ok(Some(uploads));
    };
    #[cfg(unix)]
    if recorded
        && matches!(
            refusal,
            crate::services::turn_host::HerdrRefusal::ProviderUnsupported { .. }
        )
    {
        return Ok(Some(uploads));
    }
    #[cfg(unix)]
    if let Some(owner) = owner {
        owner.refused(refusal.clone());
    }
    #[cfg(not(unix))]
    let _ = owner;
    tracing::warn!(channel_id = channel_id.get(), "{refusal}");
    let restore = super::super::super::super::admin_host_guard::return_intake_input;
    if queued_drain {
        if was_cleared.is_some() {
            restore(shared, original_channel_id, (Vec::new(), was_cleared)).await;
        }
        use super::super::super::intake_dispatch::QueuedTransitionBusyHandoff;
        return Err(Box::new(QueuedTransitionBusyHandoff {
            owned_uploads: uploads,
        }));
    }
    notify(
        http,
        shared,
        (channel_id, original_channel_id),
        refusal.to_string(),
    )
    .await;
    let input = match was_cleared {
        Some(_) => (uploads, was_cleared),
        // Nothing was taken from the session yet, so its own uploads keep leading.
        None => {
            let take = pre_admission_control::take_channel_input_state;
            let (mut taken, cleared) = take(shared, original_channel_id).await;
            taken.extend(uploads);
            (taken, Some(cleared))
        }
    };
    if !restore(shared, original_channel_id, input).await {
        return Err(refusal.to_string().into());
    }
    Ok(None)
}

pub(super) async fn notify(
    http: &Arc<serenity::http::Http>,
    shared: &SharedData,
    (channel, original): (ChannelId, ChannelId),
    refusal: String,
) {
    rate_limit_wait(shared, original).await;
    if let Err(error) = original.say(http, refusal).await {
        tracing::warn!(channel_id = channel.get(), %error, "intake refusal notice failed");
    }
}

pub(super) async fn admitted_uploads(
    http: &Arc<serenity::http::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    target: (ChannelId, ChannelId, bool),
    input: (PendingUploads, Option<bool>),
) -> Result<Option<PendingUploads>, Error> {
    admitted_owner_uploads(http, shared, provider, target, None, input).await
}
