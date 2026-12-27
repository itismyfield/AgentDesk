#[cfg(any(test, feature = "test-support"))]
pub use super::terminal_handler::native_supply::source_binding::BindingRoot;
pub(in crate::services::discord) use super::terminal_handler::native_supply::source_binding::pin_channel_source;
use super::*;
use crate::domain::human_input::native_source::Execution;
use crate::services::discord::queue_io::input_owner::refusal::NoKey;
use crate::services::tui_input::human_frame::history::v2::native::Ticket;

pub async fn prepare_channel_input(
    shared: &Arc<SharedData>,
    key: TurnKey,
    actor: Option<&Arc<CancelToken>>,
    namespace: &str,
    ticket: &Ticket,
    owner: &crate::services::discord::native_owners::ChannelOwner,
) -> Result<(), NoKey> {
    if let Some(actor) = actor {
        let current = shared.mailbox(key.channel_id).snapshot().await;
        if ticket.channel_id != key.channel_id.get()
            || ticket.owning_episode.as_ref().is_none_or(|episode| {
                episode.user_message_id != key.user_msg_id
                    || episode.generation != key.generation
                    || !key.matches_episode_nonce(Some(episode.turn_nonce.as_str()))
            })
            || key.generation != shared.restart.current_generation
            || current.active_user_message_id.map(|id| id.get()) != Some(key.user_msg_id)
            || !key.matches_episode_nonce(current.active_turn_nonce.as_deref())
            || !current
                .cancel_token
                .as_ref()
                .is_some_and(|live| Arc::ptr_eq(live, actor))
        {
            return Err("native primary actor changed".into());
        }
    }
    if let Some(episode) = &ticket.owning_episode
        && let Some(context) = episode.extra.get("execution")
    {
        verify_hosted_target(shared, key, ticket, &context).await?;
    }
    pin_channel_source(shared, namespace, ticket, owner).await
}

async fn verify_hosted_target(
    shared: &SharedData,
    key: TurnKey,
    ticket: &Ticket,
    context: &serde_json::Value,
) -> Result<(), String> {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedLookupKey, HostedRecord, HostedState, load_hosted_execution_pg,
    };
    let target = ticket.key.target();
    if !matches!(ticket.key.execution(), Some(Execution::Hosted(_))) {
        return Ok(());
    }
    let pool = shared
        .pg_pool
        .as_ref()
        .ok_or("native hosted row pool unavailable")?;
    let HostedLookup::Found(observed) = load_hosted_execution_pg(
        pool,
        HostedLookupKey::SessionKey(
            context["session_key"]
                .as_str()
                .ok_or("native session key missing")?,
        ),
    )
    .await
    else {
        return Err("native hosted row unreadable".into());
    };
    let HostedRecord::Known(record) = &observed.record else {
        return Err("native hosted row unknown".into());
    };
    if !matches!(record.state, HostedState::Pending | HostedState::Bound)
        || record.expected.is_none()
        || record.owner.provider != shared.provider.as_str()
        || record.owner.discord_token_hash != shared.token_hash
        || record.owner.channel_id != key.channel_id.get().to_string()
        || !record.holds_target(&target)
    {
        return Err("native hosted target changed".into());
    }
    Ok(())
}

pub async fn ingress_ready(shared: &SharedData, channel: ChannelId) -> bool {
    if !matches!(shared.provider, ProviderKind::Claude | ProviderKind::Codex) {
        return true;
    }
    let Some(owners) = shared.restart.native_channel_owners.get() else {
        return !crate::services::tui_o::writer::host::channel_accepts(channel.get());
    };
    match owners.existing(channel.get()).await {
        Ok(Some(owner)) => owner
            .lock()
            .await
            .settlement()
            .clear_fence()
            .is_none_or(|clear| clear.confirmed()),
        Ok(None) => true,
        Err(_) => false,
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod fixtures {
    use super::*;
    use crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot;
    use std::path::Path;

    pub fn activate(shared: &SharedData, base: &Path) {
        use crate::services::discord::shared_state::ChannelOwners;
        let root = adk_runtime::services::dcserver_singleton::acquire_for_tests(base).unwrap();
        let namespace = format!("{}/{}", shared.provider.as_str(), shared.token_hash);
        let active = ActivationRoot::activate(&root, base, &namespace).unwrap();
        assert!(
            shared
                .restart
                .native_channel_owners
                .set(ChannelOwners::new(active).unwrap())
                .is_ok()
        );
    }
}
