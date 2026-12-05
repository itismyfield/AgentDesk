//! Between two episodes of one front: a Claude Pending execution that never started, on which the
//! front's wait consumed a due, is closed before the front's next turn is published.
#![cfg(unix)]
use std::sync::Arc;

use poise::serenity_prelude::ChannelId;
use sqlx::PgPool;

use super::drive::FrontClaim;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind, resolve_session_row_pg,
};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedLookup, HostedLookupKey, HostedRecord, HostedState, load_hosted_execution_pg,
};
use crate::services::discord::SharedData;
use crate::services::discord::herdr_terminate::{
    NeverStartedTerminate, TerminationResult, terminate_never_started,
};
use crate::services::provider::ProviderKind;
use crate::services::session_host::operation_policy::terminate_enabled;
use crate::services::turn_orchestrator::RetryWaitCause;

/// Ends the never-started execution `claim`'s front waited on, then drops that wait. A turn still
/// holding the channel, a logged start or the switch off closes nothing; the next turn follows.
pub async fn recover(shared: &Arc<SharedData>, channel: ChannelId, claim: &FrontClaim) {
    let Some(pool) = shared
        .pg_pool
        .as_ref()
        .filter(|_| shared.provider == ProviderKind::Claude)
    else {
        return;
    };
    let Some(mailbox) = shared.mailbox_peek(channel) else {
        return;
    };
    let (front, number) = (claim.front().clone(), claim.number());
    let asked = front.clone();
    let named = mailbox.v2_request(move |slot| {
        let owner = slot.as_ref().ok_or("V2 not adopted")?;
        let claim = (&asked, number);
        Ok((
            owner.never_started_close_cause(claim).cloned(),
            owner.pending_unproven_notice_due(claim),
        ))
    });
    let Ok((Some(cause), notice_due)) = named.await else {
        return;
    };
    let Some(nonce) = cause.nonce() else {
        return;
    };
    let request = qualified(shared, channel, (&front, number), &cause).await;
    let result = match request {
        Some(request) => terminate_never_started(request, shared.clone(), pool).await,
        None if !notice_due => return,
        None => TerminationResult::Refused("pending recovery unavailable".into()),
    };
    let (outcome, detail) = result.outcome();
    tracing::info!(
        channel_id = channel.get(),
        execution_nonce = %nonce,
        outcome,
        %detail,
        "never-started pending recovery finished"
    );
    if result != TerminationResult::Retired {
        if notice_due
            && let Err(error) =
                crate::services::discord::queue_io::retained_notice::pending_unproven(
                    pool,
                    channel.get(),
                    nonce,
                )
                .await
        {
            tracing::warn!(channel_id = channel.get(), %error, "pending recovery notice remains owed");
        }
        return;
    }
    let nonce = nonce.to_owned();
    let ended = mailbox.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("V2 not adopted")?;
        if owner
            .never_started_close_claimed((&front, number))
            .as_deref()
            != Some(nonce.as_str())
        {
            return Ok(false);
        }
        owner.end_never_started_wait(&front, &nonce)
    });
    if let Err(error) = ended.await {
        tracing::warn!(channel_id = channel.get(), %error, "retry wait kept after its close");
    }
}

/// The request this claim and nonce may make. The switch off reads no row.
async fn qualified(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    (front, claim_number): (&super::drive::Front, u64),
    cause: &RetryWaitCause,
) -> Option<NeverStartedTerminate> {
    if !terminate_enabled() {
        return None;
    }
    let session_key = pending_key(shared.pg_pool.as_ref()?, &shared.token_hash, channel).await?;
    let lookup = HostedLookupKey::SessionKey(&session_key);
    let HostedLookup::Found(row) = load_hosted_execution_pg(shared.pg_pool.as_ref()?, lookup).await
    else {
        return None;
    };
    let HostedRecord::Known(record) = row.record else {
        return None;
    };
    let nonce = cause.nonce()?;
    let pending = record.state == HostedState::Pending
        && record.location.is_some()
        && record.expected.is_none() == matches!(cause, RetryWaitCause::PendingUnproven { .. });
    if record.execution_nonce != nonce || !pending {
        return None;
    }
    let context =
        crate::services::tui_prompt_dedupe::binding_context::execution_context("claude", nonce);
    Some(NeverStartedTerminate {
        session_key,
        session_id: context.ok()?.expected_native_session_id?,
        execution_nonce: nonce.to_owned(),
        front: front.clone(),
        claim_number,
    })
}

/// The session key of the channel's canonical Claude row.
async fn pending_key(pool: &PgPool, token_hash: &str, channel: ChannelId) -> Option<String> {
    let channel = channel.get().to_string();
    let identity = CanonicalSessionIdentity {
        kind: SessionIdentityKind::DiscordChannel,
        discord_token_hash: token_hash,
        channel_id: &channel,
    };
    let resolved = resolve_session_row_pg(pool, None, Some("claude"), Some(identity)).await;
    resolved.ok()?.map(|(_, key)| key)
}
