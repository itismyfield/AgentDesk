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

/// Ends the never-started execution `claim`'s front waited on, counts a resume, then drops that
/// wait. A turn holding the channel, a logged start or the switch off closes nothing.
pub(crate) async fn recover(shared: &Arc<SharedData>, channel: ChannelId, claim: &FrontClaim) {
    let Some((request, resumed)) = qualified(shared, channel, claim).await else {
        return;
    };
    let session = request.session_id.clone();
    let Some(pool) = shared.pg_pool.as_ref() else {
        return;
    };
    let (front, nonce) = (request.front.clone(), request.execution_nonce.clone());
    let result = terminate_never_started(request, shared.clone(), pool).await;
    let (outcome, detail) = result.outcome();
    tracing::info!(
        channel_id = channel.get(),
        execution_nonce = %nonce,
        outcome,
        %detail,
        "never-started pending recovery finished"
    );
    if result != TerminationResult::Retired {
        return;
    }
    if let Some(logical) = resumed {
        let counted =
            crate::services::claude::herdr_turn::resume_strikes::retired(&logical, &session);
        if let Err(error) = counted {
            tracing::warn!(channel_id = channel.get(), %error, "never-started resume not counted");
        }
    }
    let mailbox = shared.mailbox(channel);
    let ended = mailbox.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("V2 not adopted")?;
        owner.end_never_started_wait(&front, &nonce)
    });
    if let Err(error) = ended.await {
        tracing::warn!(channel_id = channel.get(), %error, "retry wait kept after its close");
    }
}

/// The request the current claim may make, with the owner's logical key for a resume; a front with
/// no such wait, or a node with the switch off, reads no row at all.
async fn qualified(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    claim: &FrontClaim,
) -> Option<(NeverStartedTerminate, Option<String>)> {
    if shared.provider != ProviderKind::Claude {
        return None;
    }
    let (front, number) = (claim.front().clone(), claim.number());
    let asked = front.clone();
    let mailbox = shared.mailbox_peek(channel)?;
    let named = mailbox.v2_request(move |slot| {
        Ok(slot
            .as_ref()
            .and_then(|owner| owner.never_started_close_claimed((&asked, number))))
    });
    let nonce = named.await.ok()??;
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
    let pending = record.state == HostedState::Pending && record.expected.is_some();
    if record.execution_nonce != nonce || !pending {
        return None;
    }
    let context =
        crate::services::tui_prompt_dedupe::binding_context::execution_context("claude", &nonce);
    let context = context.ok()?;
    let resumed = (context.launch_mode == "resume").then(|| record.owner.logical_key.clone());
    let request = NeverStartedTerminate {
        session_key,
        session_id: context.expected_native_session_id?,
        execution_nonce: nonce,
        front,
        claim_number: number,
    };
    Some((request, resumed))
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
