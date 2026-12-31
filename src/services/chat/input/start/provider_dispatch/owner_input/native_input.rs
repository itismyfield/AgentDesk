use super::super::super::writer_turn;
use super::*;
use crate::services::chat::finish::{TurnKey, active_supply, native_prepare};
use crate::services::chat::native_owners::ChannelOwner;
use crate::services::chat::queue::input_owner::refusal::NoKey;
use crate::services::chat::queue::input_owner::{early_pending, notice, recovery};
use crate::services::tui_input::human_frame::history::v2::native::{Episode, Intent};
use std::sync::Arc;

pub(super) struct Producer {
    shared: Shared,
    key: TurnKey,
    actor: Option<std::sync::Arc<CancelToken>>,
    intent: Intent,
    started_before: std::time::Instant,
    #[cfg(any(test, feature = "test-support"))]
    binding_root: Option<std::path::PathBuf>,
}

impl Producer {
    pub(super) fn at(
        shared: Shared,
        mut key: TurnKey,
        actor: Option<std::sync::Arc<CancelToken>>,
    ) -> Self {
        let intent = match &actor {
            Some(actor) => {
                let nonce = actor.turn_nonce().unwrap_or_default().to_owned();
                key = key.with_episode_nonce(Some(&nonce));
                Intent::Primary(Episode {
                    user_message_id: key.user_msg_id,
                    turn_nonce: nonce,
                    generation: key.generation,
                    extra: Default::default(),
                })
            }
            None => Intent::Follower,
        };
        Self {
            shared,
            key,
            actor,
            intent,
            started_before: std::time::Instant::now(),
            #[cfg(any(test, feature = "test-support"))]
            binding_root: crate::services::tui_prompt_dedupe::binding_events::test_root(),
        }
    }

    async fn unwind(&self, actor: Arc<CancelToken>) {
        let finish = crate::services::chat::mailbox_finish::mailbox_finish_turn_if_matches_episode_started_before_with_actor_without_completion(
            &self.shared, &self.shared.provider, self.key.channel_id, self.key.user_msg_id.into(),
            actor.turn_nonce().map(str::to_owned), self.started_before, Some(actor),
        ).await;
        if finish.removed_token.is_some() {
            crate::services::chat::saturating_decrement_global_active(&self.shared);
            if finish.has_pending {
                crate::services::chat::schedule_deferred_idle_queue_kickoff(
                    self.shared.clone(),
                    self.shared.provider.clone(),
                    self.key.channel_id,
                    "native_pre_key_unwind",
                );
            }
        }
    }

    fn wrap_channel(
        self: &Arc<Self>,
        leaf: effect::Leaf,
        owner: Arc<ChannelOwner>,
    ) -> effect::Leaf {
        let producer = self.clone();
        Box::new(move |frame| {
            #[cfg(any(test, feature = "test-support"))]
            let _binding_root =
                native_prepare::BindingRoot::enter(producer.binding_root.as_deref());
            let prepared = (|| {
                let (namespace, ticket) =
                    crate::services::tui_input::human_frame::history::v2::scoped_channel_ticket()?;
                if ticket.channel_id != producer.key.channel_id.get()
                    || ticket.owning_episode
                        != producer
                            .intent
                            .episode(ticket.key.primary().ok_or("native original missing")?)?
                {
                    return Err(NoKey::from("native input owner changed"));
                }
                tokio::runtime::Handle::current().block_on(native_prepare::prepare_channel_input(
                    &producer.shared,
                    producer.key,
                    producer.actor.as_ref(),
                    &namespace,
                    &ticket,
                    &owner,
                ))
            })();
            if let Err(error) = prepared {
                scope::vetoed(error.as_str());
                return Ok(effect::Completion::NotSent(error));
            }
            leaf(frame)
        })
    }

    async fn submit_front(
        self,
        mailbox: &ChannelMailboxHandle,
        front: Option<FrontClaim>,
        prepared: PreparedPayload,
        clock: Clock,
        leaf: effect::Leaf,
    ) -> Result<effect::Completion, Failure> {
        use futures::FutureExt;
        let producer = Arc::new(self);
        let actor = producer
            .actor
            .clone()
            .filter(|_| producer.key.generation == producer.shared.restart.current_generation);
        let stopped = {
            let actor = actor.clone();
            let mailbox = mailbox.clone();
            let before = producer.started_before;
            let message = producer.key.user_msg_id.into();
            async move {
                let Some(actor) = actor else {
                    return Ok(false);
                };
                mailbox
                    .close_native_input_before_key(message, actor, before)
                    .await
            }
            .boxed()
            .shared()
        };
        let submitted = async {
            let owners = producer
                .shared
                .restart
                .native_channel_owners
                .get()
                .ok_or_else(|| Failure::before_key("native channel owner not active"))?;
            let owner = owners
                .channel(producer.key.channel_id.get())
                .await
                .map_err(Failure::before_key)?;
            pump::submit_channel_front(
                mailbox,
                front,
                prepared,
                producer.intent.clone(),
                clock,
                producer.wrap_channel(leaf, owner.clone()),
                (
                    owner,
                    producer.shared.restart.grant_fence(),
                    stopped.clone(),
                ),
            )
            .await
        }
        .await;
        let unsent = match &submitted {
            Ok(completion) => matches!(completion, effect::Completion::NotSent(_)),
            Err(failure) => failure.proof().no_key(),
        };
        if (unsent || stopped.peek().is_some())
            && let Some(actor) = actor
        {
            stopped.await.map_err(Failure::before_key)?;
            producer.unwind(actor).await;
        }
        submitted
    }
}

pub(super) fn for_front(
    turn: &StreamingTurn<'_>,
    claim: &FrontClaim,
    primary: bool,
) -> Option<Producer> {
    let channel = ChannelId::new(turn.channel_id);
    if !writer_turn::owns(turn.provider, channel) {
        return None;
    }
    let shared = turn.shared?.clone();
    let key = TurnKey::new(
        channel,
        claim.front().1.message_id,
        shared.restart.current_generation,
    );
    let mut producer = Producer::at(shared, key, primary.then(|| turn.cancel.clone()));
    if let (Intent::Primary(episode), Some(context)) = (&mut producer.intent, &turn.native_context)
    {
        episode.extra.insert("execution".into(), context.clone());
    }
    Some(producer)
}

pub(super) fn submit(
    (mailbox, clock): (&ChannelMailboxHandle, Clock),
    front: Option<FrontClaim>,
    prepared: PreparedPayload,
    leaf: effect::Leaf,
    native: Option<Producer>,
) -> Attempt {
    let native = native.ok_or_else(|| {
        Failure::veto(NoKey::new(
            Cause::OutputNotReady,
            "native channel owner required",
        ))
    })?;
    tokio::runtime::Handle::current()
        .block_on(native.submit_front(mailbox, front, prepared, clock, leaf))?
        .for_handoff()
}

#[cfg(test)]
pub(super) mod tests;

async fn drain_notices(
    shared: &Shared,
    channel: ChannelId,
    owner: Option<&ChannelOwner>,
    mailbox: &ChannelMailboxHandle,
    retry: bool,
) -> Result<bool, String> {
    let Some(pool) = &shared.pg_pool else {
        return Ok(false);
    };
    if let Some(owner) = owner {
        let ended = active_supply::recover_ended(shared, channel, owner, None, None);
        let recovery = Box::pin(ended).await;
        if let Err(detail) = &recovery {
            tracing::warn!(channel_id = channel.get(), %detail, "native execution recovery pending");
        }
        if recovery.is_ok()
            || crate::services::session_host::thread_host::switching(channel.get()).is_none()
        {
            let result = owner.lock().await.refresh_restart_notices(mailbox).await;
            result.map_err(|e| format!("{e:?}"))?;
        }
    }
    let owed =
        || mailbox.v2_request(|slot| Ok(slot.as_ref().is_some_and(|q| q.owes_restart_notice())));
    if retry && !owed().await? {
        return Ok(false);
    }
    let provider = shared.provider.as_str();
    let result = notice::drain(pool, mailbox, provider, channel.get(), Some(shared)).await;
    let owed = owner.is_some() && owed().await?;
    if let Err(error) = result {
        if !owed {
            return Err(error);
        }
        tracing::warn!(channel_id = channel.get(), %error, "restart notice retained for retry");
    }
    Ok(owed)
}

fn retry_restart_notice(
    shared: &Shared,
    channel: ChannelId,
    mailbox: ChannelMailboxHandle,
    owner: &Arc<ChannelOwner>,
) {
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    let Some(lease) = owner.claim_restart_notice_retry() else {
        return;
    };
    let (owner, runtime) = (Arc::downgrade(owner), Arc::downgrade(shared));
    let mut changes = shared.restart.grant_fence().changes();
    tokio::spawn(async move {
        let _lease = lease;
        let mut delay = Duration::from_secs(5);
        loop {
            let Some(shared) = runtime.upgrade() else {
                return;
            };
            let active = !shared.restart.shutting_down.load(Ordering::SeqCst);
            drop(shared);
            tokio::select! {
                _ = mailbox.recovery_done().wait_for_retirement() => return,
                changed = changes.changed() => { if changed.is_err() { return }; continue },
                _ = tokio::time::sleep(delay), if active => {}
            }
            let (Some(shared), Some(owner)) = (runtime.upgrade(), owner.upgrade()) else {
                return;
            };
            if shared.restart.shutting_down.load(Ordering::SeqCst) {
                continue;
            }
            match drain_notices(&shared, channel, Some(&owner), &mailbox, true).await {
                Ok(false) => {
                    early_pending::sweep_boot(&shared, channel).await;
                    return;
                }
                Err(error) => {
                    tracing::warn!(channel_id = channel.get(), %error, "restart notice remains owed")
                }
                Ok(true) => {}
            }
            delay = (delay * 2).min(Duration::from_secs(60));
        }
    });
}

pub(super) async fn recover(shared: &Shared, channel: ChannelId) -> bool {
    let persistence = crate::services::chat::queue_dispatch::persistence_context;
    let queue = crate::services::turn_orchestrator::v2_queue;
    let queue = queue(&persistence(shared, &shared.provider, channel), channel);
    let now = chrono::Utc::now().timestamp_millis().max(0) as u64;
    let owners = shared.restart.native_channel_owners.get();
    let native = writer_turn::owns(&shared.provider, channel)
        || (matches!(shared.provider, ProviderKind::Claude | ProviderKind::Codex)
            && owners.is_some_and(|owners| owners.knows(channel.get())));
    let recovered = async {
        let queue = queue?;
        let owners = native
            .then(|| owners.ok_or("native channel owner not active"))
            .transpose()?;
        let mailbox = shared.mailbox(channel);
        let pool = shared.pg_pool.as_ref();
        recovery::prepare_owner(&mailbox, queue, pool, channel.get(), now).await?;
        let recovered_owner = if let Some(owners) = owners {
            let owner = owners.channel(channel.get()).await?;
            owners.recover_source_grants(channel.get(), &owner).await?;
            Box::pin(active_supply::recover_head(shared, channel, &owner, now)).await?;
            let result = owner.lock().await.recover_no_first_keys(&mailbox).await;
            result.map_err(|error| format!("{error:?}"))?;
            Some(owner)
        } else {
            None
        };
        if drain_notices(shared, channel, recovered_owner.as_deref(), &mailbox, false).await?
            && let Some(owner) = recovered_owner
        {
            retry_restart_notice(shared, channel, mailbox, &owner);
        }
        Ok::<(), String>(())
    }
    .await;
    match recovered {
        Ok(()) => {
            early_pending::sweep_boot(shared, channel).await;
            shared.clone().resume_owed(channel).await;
            if native {
                active_supply::resume_at_boot(shared.clone(), channel.get());
            }
            shared.wake_owner_drive(channel);
            true
        }
        Err(error) => {
            tracing::warn!(channel_id = channel.get(), %error, "owner recovery held");
            false
        }
    }
}
