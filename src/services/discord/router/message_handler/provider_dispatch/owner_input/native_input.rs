//! Explicit producer intent survives cold launch; the scope observes keys before it unwinds.
use super::*;
use crate::services::discord::queue_io::input_owner::refusal::NoKey;
use crate::services::discord::turn_finalizer::{TurnKey, native_prepare};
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

    async fn unwind(&self) {
        let Some(actor) = &self.actor else {
            return;
        };
        if self.key.generation != self.shared.restart.current_generation {
            return;
        }
        let finish = crate::services::discord::mailbox_finish::mailbox_finish_turn_if_matches_episode_started_before_with_actor_without_completion(
            &self.shared, &self.shared.provider, self.key.channel_id, self.key.user_msg_id.into(),
            actor.turn_nonce().map(str::to_owned), self.started_before, Some(actor.clone()),
        ).await;
        if let Some(removed) = finish.removed_token {
            removed.mark_completion_cleanup();
            removed
                .cancelled
                .store(true, std::sync::atomic::Ordering::Relaxed);
            crate::services::discord::saturating_decrement_global_active(&self.shared);
            if finish.has_pending {
                crate::services::discord::schedule_deferred_idle_queue_kickoff(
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
        owner: Arc<adk_discord::services::discord::native_owners::ChannelOwner>,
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
                        != producer.intent.episode(
                            ticket.key["identity"]["primary"]
                                .as_u64()
                                .ok_or("native original missing")?,
                        )?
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
        let producer = Arc::new(self);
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
        let completion = pump::submit_channel_front(
            mailbox,
            front,
            prepared,
            producer.intent.clone(),
            clock,
            producer.wrap_channel(leaf, owner.clone()),
            owner,
        )
        .await?;
        if matches!(completion, effect::Completion::NotSent(_)) {
            producer.unwind().await;
        }
        Ok(completion)
    }
}

pub(super) fn for_front(
    turn: &StreamingTurn<'_>,
    claim: &FrontClaim,
    primary: bool,
) -> Option<Producer> {
    if !matches!(turn.provider, ProviderKind::Claude | ProviderKind::Codex)
        || !crate::services::tui_o::writer::host::channel_accepts(turn.channel_id)
    {
        return None;
    }
    let shared = turn.shared?.clone();
    let key = TurnKey::new(
        ChannelId::new(turn.channel_id),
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
    let completion = match native {
        Some(native) => tokio::runtime::Handle::current()
            .block_on(native.submit_front(mailbox, front, prepared, clock, leaf))?,
        None => tokio::runtime::Handle::current()
            .block_on(pump::submit_front(mailbox, front, prepared, clock, leaf))?,
    };
    completion.for_handoff()
}

#[cfg(test)]
mod tests;

/// A restarted owner re-adopts the channel's V2 queue, settles a head whose window passed,
/// projects history and posts owed notices, then wakes its drive.
pub(super) async fn recover(shared: &Shared, channel: ChannelId) {
    use crate::services::discord::queue_io::input_owner::recovery;
    use crate::services::tui_input::human_frame::history::v2::Registry;
    let persistence = crate::services::discord::queue_dispatch::persistence_context;
    let queue = crate::services::turn_orchestrator::v2_queue;
    let queue = queue(&persistence(shared, &shared.provider, channel), channel);
    let now = chrono::Utc::now().timestamp_millis().max(0) as u64;
    let native = matches!(shared.provider, ProviderKind::Claude | ProviderKind::Codex)
        && (crate::services::tui_o::writer::host::channel_accepts(channel.get())
            || shared
                .restart
                .native_channel_owners
                .get()
                .is_some_and(|owners| owners.knows(channel.get())));
    let history = if native {
        shared
            .restart
            .native_channel_owners
            .get()
            .ok_or_else(|| "native channel owner not active".to_owned())
            .map(|_| None)
    } else {
        Registry::runtime().map(Some)
    };
    let recovered = match (queue, history) {
        (Ok(queue), Ok(history)) => {
            let at = (shared.provider.as_str(), channel.get(), now);
            let pool = shared.pg_pool.as_ref();
            recovery::recover_owner(&shared.mailbox(channel), queue, history, pool, at).await
        }
        (Err(error), _) | (_, Err(error)) => Err(error),
    };
    let recovered = match (recovered, native) {
        (Ok(count), true) => {
            async {
                let owners = shared
                    .restart
                    .native_channel_owners
                    .get()
                    .ok_or("native owner not active")?;
                let owner = owners.channel(channel.get()).await?;
                owners.recover_source_grants(channel.get(), &owner).await?;
                owner
                    .lock()
                    .await
                    .recover_no_first_keys(&shared.mailbox(channel))
                    .await
                    .map_err(|error| format!("{error:?}"))?;
                Ok(count)
            }
            .await
        }
        (result, _) => result,
    };
    match recovered {
        Ok(_) => {
            crate::services::discord::queue_io::input_owner::early_pending::sweep_boot(
                shared, channel,
            )
            .await;
            claude_handoff::recover(shared.clone(), channel);
            crate::services::discord::commands::effort_restart::resume_owed(shared, channel).await;
            if native {
                crate::services::discord::turn_finalizer::active_supply::resume_at_boot(
                    shared.clone(),
                    channel.get(),
                );
            }
            wake(shared, channel);
        }
        Err(error) => tracing::warn!(channel_id = channel.get(), %error, "owner recovery held"),
    }
}
