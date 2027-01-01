use crate::domain::{ids::UserId, provider::ProviderKind};
use crate::services::chat::turn_admission::{
    TurnBotIds, TurnMessage, should_skip_for_missing_required_mention, turn_message_rejection,
};
use crate::services::chat::{
    DiscordBotSettings, session_runtime, session_runtime::RuntimeChannelBindingStatus, settings,
    shared_state::TurnIo,
};
use futures::future::BoxFuture;

use crate::domain::ids::{ChannelId, MessageId};
use crate::logging::intake_stage::Span;
use crate::services::chat::input::queue_commit::{
    IntakeQueueCommitEffects, IntakeQueueCommitSource, IntakeQueuePendingReactionPolicy,
    PendingReactionRepair, SoftInterventionCommitRequest, SoftInterventionSpec,
    commit_soft_intervention_transaction,
};
use crate::services::chat::input::{busy_queue, busy_send, dispatch, lost_notice};
use crate::services::chat::queue::transport::IntakeDeps;
use crate::services::chat::queue_reactions;
use crate::services::chat::{
    Data, Error, Intervention, SharedData, bot_runtime, mailbox_enqueue_intervention,
};
use dispatch::{IntakeSubmission, LocalAdmissionPermit};
use std::sync::Arc;

async fn queued_interventions(
    shared: &SharedData,
    channel: ChannelId,
) -> Result<Vec<Intervention>, String> {
    let mailbox = shared
        .mailbox_peek(channel)
        .ok_or("input owner unavailable")?;
    let items = mailbox
        .v2_request(|slot| {
            let owner = slot.as_ref().ok_or("input owner unavailable")?;
            let from = owner
                .snapshot
                .head_injection
                .as_ref()
                .map_or(0, |head| head.members().count());
            Ok(owner
                .snapshot
                .items
                .iter()
                .skip(from)
                .cloned()
                .collect::<Vec<_>>())
        })
        .await?;
    let (now, instant) = (std::time::SystemTime::now(), std::time::Instant::now());
    Ok(items
        .into_iter()
        .map(|item| {
            crate::services::turn_orchestrator::pending_queue_item_to_intervention(
                item, now, instant,
            )
        })
        .collect())
}

async fn original_still_queued(
    shared: &SharedData,
    channel: ChannelId,
    message: MessageId,
) -> bool {
    queued_interventions(shared, channel)
        .await
        .map(|items| {
            items.iter().any(|item| {
                item.message_id == message || item.source_message_ids.contains(&message)
            })
        })
        .unwrap_or(true)
}

struct IntakeGateQueueEffects<'a> {
    receiver: &'a Data,
    data: &'a Data,
}

async fn notify_pending_reaction_failure_http(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    message_id: MessageId,
) {
    (shared.runtime_ports.queue_reaction_failed)(channel_id, shared, message_id).await;
}

impl IntakeQueueCommitEffects for IntakeGateQueueEffects<'_> {
    fn enqueue_soft_intervention(
        &mut self,
        intervention: SoftInterventionSpec,
    ) -> BoxFuture<'_, crate::services::chat::queue_dispatch::MailboxEnqueueOutcome> {
        Box::pin(async move {
            let channel_id = intervention.channel_id;
            let human = !intervention.author_is_bot;
            let outcome = mailbox_enqueue_intervention(
                &self.data.shared,
                &self.data.provider,
                channel_id,
                intervention.into_intervention(),
            )
            .await;
            if human && outcome.enqueued && outcome.persistence_error.is_none() {
                self.data.shared.note_live_history(channel_id);
            }
            outcome
        })
    }

    fn repair_queued_source_pending_reaction(
        &mut self,
        channel_id: ChannelId,
        message_id: MessageId,
        policy: IntakeQueuePendingReactionPolicy,
    ) -> BoxFuture<'_, Option<PendingReactionRepair>> {
        Box::pin(async move {
            repair_queued_source_pending_reaction_from_mailbox(
                &self.data.shared,
                channel_id,
                message_id,
                policy,
            )
            .await
        })
    }

    fn notify_pending_reaction_failure(
        &mut self,
        channel_id: ChannelId,
        message_id: MessageId,
    ) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            notify_pending_reaction_failure_http(&self.data.shared, channel_id, message_id).await;
        })
    }

    fn advance_checkpoint(&mut self, channel_id: ChannelId, message_id: MessageId) -> u64 {
        self.receiver.checkpoint(channel_id, message_id)
    }
}

async fn repair_queued_source_pending_reaction_from_mailbox(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    message_id: MessageId,
    policy: IntakeQueuePendingReactionPolicy,
) -> Option<PendingReactionRepair> {
    let queue = queued_interventions(shared, channel_id).await.ok()?;
    let intervention = queue.iter().find(|intervention| {
        intervention.message_id == message_id
            || intervention.source_message_ids.contains(&message_id)
    })?;
    let queued_generation = intervention
        .source_message_queued_generations()
        .into_iter()
        .find(|source| source.message_id == message_id)?
        .queued_generation;
    let emoji = match policy {
        IntakeQueuePendingReactionPolicy::QueueState => {
            crate::services::chat::queue_reactions::QUEUE_STANDALONE_PENDING_REACTION
        }
        IntakeQueuePendingReactionPolicy::Static(emoji) => emoji,
    };
    let delivered = crate::services::chat::queue_marker::note_added_queued_generation(
        shared,
        channel_id,
        message_id,
        emoji,
        queued_generation,
        "intake_gate_queue_pending",
    )
    .await;
    if delivered {
        let still_queued = original_still_queued(shared, channel_id, message_id).await;
        if !still_queued {
            crate::services::chat::queue_marker::note_removed_queued_generation(
                shared,
                channel_id,
                message_id,
                emoji,
                queued_generation,
                "intake_gate_queue_pending_self_heal",
            )
            .await;
            tracing::info!(
                channel_id = channel_id.get(),
                message = message_id.get(),
                emoji = %emoji,
                queued_generation,
                "duplicate queue-pending reaction repaired after dequeue promotion; removed stale reaction"
            );
        }
    }
    Some(PendingReactionRepair { emoji, delivered })
}

pub struct LiveDelivery<'a> {
    pub deps: &'a IntakeDeps<'a>,
    pub receiver: &'a Data,
    pub data: &'a Data,
    pub live: &'a busy_send::LiveText<'a>,
    pub attachment_local_permit: Option<LocalAdmissionPermit>,
    pub event_started: std::time::Instant,
    pub event_message: u64,
    pub user_name: &'a str,
    pub submission: Box<dyn FnOnce() -> IntakeSubmission + Send + 'a>,
}

pub async fn finish_live_message(delivery: LiveDelivery<'_>) -> Result<(), Error> {
    let LiveDelivery {
        deps,
        receiver: receiver_data,
        data,
        live,
        attachment_local_permit,
        event_started,
        event_message,
        user_name,
        submission,
    } = delivery;
    let channel_id = live.channel_id;
    let original = live.message_id;
    let actor = Span::start(event_message, "owner_actor");
    let adoption = crate::services::chat::queue::input_owner::ingress::adopt(
        &data.shared,
        &data.provider,
        channel_id,
    )
    .await;
    actor.finish(match adoption {
        Ok(true) => "owned",
        Ok(false) => "not_owned",
        Err(_) => "unreadable",
    });
    if busy_send::offered((receiver_data, data), live).await {
        return Ok(());
    }

    let direct =
        adoption == Ok(true) && crate::services::tui_o::cutover::owns_output(channel_id.get());
    if data.shared.channel_restart_recovery_pending(channel_id)
        || !data.shared.ready_for_input(channel_id, false).await
    {
        let mut queue_effects = IntakeGateQueueEffects {
            receiver: receiver_data,
            data,
        };
        let commit = commit_soft_intervention_transaction(
            &mut queue_effects,
            SoftInterventionCommitRequest {
                source: IntakeQueueCommitSource::ReconcileGate,
                intervention: busy_queue::spec(live),
                pending_reaction: IntakeQueuePendingReactionPolicy::Static(
                    queue_reactions::QUEUE_RECONCILE_PENDING_REACTION,
                ),
            },
        )
        .await;
        lost_notice::notify_if_lost(
            &data.shared,
            (channel_id, original),
            &commit.mailbox_outcome,
            "reconcile_gate",
        )
        .await;
        return Ok(());
    }

    if data
        .shared
        .restart
        .restart_pending
        .load(std::sync::atomic::Ordering::Relaxed)
        || (!direct && data.shared.restart.input_grants.stopped())
    {
        let is_shutting_down = data
            .shared
            .restart
            .shutting_down
            .load(std::sync::atomic::Ordering::Relaxed);

        let mut queue_effects = IntakeGateQueueEffects {
            receiver: receiver_data,
            data,
        };
        let commit = commit_soft_intervention_transaction(
            &mut queue_effects,
            SoftInterventionCommitRequest {
                source: IntakeQueueCommitSource::DrainMode,
                intervention: busy_queue::spec(live),
                pending_reaction: IntakeQueuePendingReactionPolicy::QueueState,
            },
        )
        .await;

        if !commit.accepted() {
            lost_notice::notify_if_lost(
                &data.shared,
                (channel_id, original),
                &commit.mailbox_outcome,
                "drain_mode",
            )
            .await;
            return Ok(());
        }
        tracing::info!(
            channel_id = channel_id.get(),
            message_id = original.get(),
            shutting_down = is_shutting_down,
            global_stop = data.shared.restart.input_grants.stopped(),
            "restart drain retained queued input"
        );

        if is_shutting_down && commit.checkpoint_advanced() {
            bot_runtime::persist_last_message_checkpoints(
                &receiver_data.shared,
                &receiver_data.provider,
            );
        }
        return Ok(());
    }

    let ts = chrono::Local::now().format("%H:%M:%S");
    let preview = crate::services::chat::prompt::text_trim::truncate_str(live.text, 60);
    tracing::info!("  [{ts}] ◀ [{user_name}] {preview}");
    if attachment_local_permit.is_none() {
        crate::logging::intake_stage::mark(original.get(), "recv", None);
    }
    let trace = crate::logging::intake_timing::begin(original.get(), event_started);

    let checkpoint = move || {
        receiver_data.checkpoint(channel_id, original);
    };
    let submission = submission();
    use tracing::Instrument as _;
    if let Some(permit) = attachment_local_permit {
        dispatch::finish_admitted_local(deps, permit, submission)
            .instrument(trace)
            .await?;
        checkpoint();
    } else {
        dispatch::dispatch_live_text_intake(deps, submission, Box::new(checkpoint))
            .instrument(trace)
            .await?;
    }
    Ok(())
}

const MSG_DEDUP_TTL: std::time::Duration = std::time::Duration::from_secs(60);

use crate::services::chat::shared_state::{IntakeStamp as DuplicateStamp, LiveIntakes};
use tokio::sync::watch;
type MessageDigests = dashmap::DashMap<String, DuplicateStamp>;

pub struct IntakePosition<'a> {
    order: &'a LiveIntakes,
    channel: ChannelId,
    message: MessageId,
    done: watch::Sender<()>,
    routing: bool,
}

impl<'a> IntakePosition<'a> {
    pub fn enter(order: &'a LiveIntakes, channel: ChannelId, message: MessageId) -> Self {
        let (done, _) = watch::channel(());
        {
            let mut entry = order.channels.entry(channel).or_default();
            let input = entry.messages.entry(message).or_default();
            if input.pending.is_empty()
                && input
                    .receiver
                    .as_ref()
                    .is_some_and(|(_, _, t)| t.elapsed() >= MSG_DEDUP_TTL)
            {
                input.receiver = None;
            }
            input.pending.push(done.clone());
        }
        Self {
            order,
            channel,
            message,
            done,
            routing: false,
        }
    }

    pub fn receives(&self, parent: ChannelId, name: Option<&str>, provider: &ProviderKind) -> bool {
        let Some(binding) = settings::direct_role_binding(parent, name) else {
            return true;
        };
        let Some(current) = binding.provider else {
            return true;
        };
        if !settings::single_channel(parent)
            || !crate::config_live_reload::current()
                .is_some_and(|c| c.discord.channel_ai_switch.contains(&binding.role_id))
        {
            return &current == provider;
        }
        let now = std::time::Instant::now();
        let sweep = {
            let mut last = self.order.last_sweep.lock().expect("intake sweep");
            if last.is_none_or(|t| now.saturating_duration_since(t) >= MSG_DEDUP_TTL) {
                *last = Some(now);
                true
            } else {
                false
            }
        };
        if sweep {
            self.order.channels.retain(|_, ch| {
                ch.messages.retain(|_, input| {
                    !input.pending.is_empty()
                        || input.receiver.as_ref().is_some_and(|(_, _, seen)| {
                            now.saturating_duration_since(*seen) < MSG_DEDUP_TTL
                        })
                });
                !ch.idle()
            });
        }
        let mut entry = self.order.channels.entry(self.channel).or_default();
        let input = entry.messages.get_mut(&self.message).expect("live input");
        let retained = input
            .receiver
            .get_or_insert_with(|| (binding.role_id.clone(), current.clone(), now));
        if retained.0 != binding.role_id {
            *retained = (binding.role_id, current, now);
        }
        &retained.1 == provider
    }

    pub async fn route(&mut self) {
        if self.routing {
            return;
        }
        loop {
            let mut earlier = {
                let mut entry = self.order.channels.entry(self.channel).or_default();
                if let Some(done) = entry.transfer.as_ref().or_else(|| {
                    entry
                        .messages
                        .range(..self.message)
                        .rev()
                        .find_map(|(_, input)| input.pending.last())
                }) {
                    done.subscribe()
                } else {
                    entry.routing += 1;
                    self.routing = true;
                    return;
                }
            };
            let _ = earlier.changed().await;
        }
    }

    pub fn release_route(&mut self) -> bool {
        self.leave_route(true)
    }

    fn leave_route(&mut self, resume: bool) -> bool {
        if !std::mem::take(&mut self.routing) {
            return false;
        }
        let mut entry = self.order.channels.entry(self.channel).or_default();
        entry.routing -= 1;
        entry.routing == 0 && resume && std::mem::take(&mut entry.deferred)
    }
}

impl Drop for IntakePosition<'_> {
    fn drop(&mut self) {
        self.leave_route(false);
        self.order
            .channels
            .remove_if_mut(&self.channel, |_, entry| {
                if let std::collections::btree_map::Entry::Occupied(mut input) =
                    entry.messages.entry(self.message)
                {
                    let state = input.get_mut();
                    state.pending.retain(|done| !done.same_channel(&self.done));
                    if state.pending.is_empty() && state.receiver.is_none() {
                        input.remove();
                    }
                }
                entry.idle()
            });
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arrival {
    First,
    Promoted,
    ParentOwns,
    Duplicate,
    Changed,
}

pub fn sweep_message_ids(entries: &MessageDigests, now: std::time::Instant) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static LAST_CLEANUP: AtomicU64 = AtomicU64::new(0);
    static EPOCH: std::sync::LazyLock<std::time::Instant> =
        std::sync::LazyLock::new(std::time::Instant::now);
    let elapsed = now.duration_since(*EPOCH).as_nanos() as u64;
    let last = LAST_CLEANUP.load(Ordering::Relaxed);
    if (last == 0
        || elapsed.saturating_sub(last) >= std::time::Duration::from_secs(30).as_nanos() as u64)
        && LAST_CLEANUP
            .compare_exchange(last, elapsed, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        entries.retain(|key, stamp| {
            !key.starts_with("mid:") || now.duration_since(stamp.0) < MSG_DEDUP_TTL
        });
    }
}

fn begin_arrival(
    entries: &MessageDigests,
    key: &str,
    now: std::time::Instant,
    thread: bool,
) -> Result<DuplicateStamp, Arrival> {
    use dashmap::mapref::entry::Entry;
    match entries.entry(key.to_owned()) {
        Entry::Vacant(entry) => {
            entry.insert((now, thread, session_runtime::read_deadline()));
            Err(Arrival::First)
        }
        Entry::Occupied(mut entry) => {
            let seen = *entry.get();
            if now.duration_since(seen.0) >= MSG_DEDUP_TTL {
                entry.insert((now, thread, session_runtime::read_deadline()));
                Err(Arrival::First)
            } else if thread && !seen.1 {
                Ok(seen)
            } else {
                Err(Arrival::Duplicate)
            }
        }
    }
}

pub async fn admit_message_id(
    entries: &MessageDigests,
    provider: &ProviderKind,
    message: MessageId,
    parent: Option<ChannelId>,
    now: std::time::Instant,
    parent_owns: impl std::future::Future<Output = bool>,
) -> Arrival {
    let key = format!("mid:{message}");
    let stamp = match begin_arrival(entries, &key, now, parent.is_some()) {
        Ok(stamp) => stamp,
        Err(decision) => return decision,
    };
    let Some(parent) = parent else {
        return Arrival::Changed;
    };
    let owns = parent_owns.await;
    let dashmap::mapref::entry::Entry::Occupied(mut entry) = entries.entry(key) else {
        return Arrival::Changed;
    };
    if *entry.get() != stamp {
        return Arrival::Changed;
    }
    let taken = owns
        || !crate::services::chat::input::busy_send::thread_may_take(provider, parent, message);
    entry.insert((now, true, session_runtime::read_deadline()));
    if taken {
        Arrival::ParentOwns
    } else {
        Arrival::Promoted
    }
}

pub async fn try_begin_arrival(
    data: &Data,
    channel: ChannelId,
    original: MessageId,
    parent: Option<ChannelId>,
    dedup: crate::logging::intake_stage::Span,
) -> bool {
    let now = std::time::Instant::now();
    let entries = &data.shared.dispatch.intake_dedup;
    sweep_message_ids(entries, now);
    let arrival = admit_message_id(
        entries,
        &data.provider,
        original,
        parent,
        now,
        parent_owns_message(&data.shared, parent, original),
    )
    .await;
    dedup.finish(match arrival {
        Arrival::First => "first",
        Arrival::Promoted => "promoted",
        Arrival::ParentOwns => "parent_owned",
        Arrival::Duplicate => "duplicate",
        Arrival::Changed => "stamp_changed",
    });
    if !matches!(arrival, Arrival::First | Arrival::Promoted) {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(
            "  [{ts}] ⏭ MSG-DEDUP: skipping message {} in channel {} ({arrival:?})",
            original,
            channel
        );
        return false;
    }
    true
}

pub async fn parent_owns_message(
    shared: &SharedData,
    parent: Option<ChannelId>,
    message: MessageId,
) -> bool {
    let Some(parent) = parent else { return false };
    let read = crate::logging::intake_stage::Span::start(message.get(), "dedup_actor");
    let owns = parent_holds(shared, parent, message).await;
    read.finish(if owns { "parent_owned" } else { "not_owned" });
    owns
}

async fn parent_holds(shared: &SharedData, parent: ChannelId, message: MessageId) -> bool {
    use crate::services::turn_orchestrator::queued_head::v2_types::InputLocation;
    if let Some(mailbox) = shared.mailbox_peek(parent) {
        let running = mailbox.snapshot().await;
        if running.active_user_message_id == Some(message)
            || running.active_absorbed_source_ids.contains(&message)
        {
            return true;
        }
        match mailbox.v2_input_location(message.get()).await {
            Ok(InputLocation::Queued | InputLocation::Held) => return true,
            Ok(InputLocation::Left) => return false,
            Ok(InputLocation::Unobserved) | Err(_) => {}
        }
    }
    crate::services::turn_orchestrator::read_channel_queue(
        &shared.provider,
        &shared.token_hash,
        parent,
    )
    .unwrap_or_else(|error| {
        tracing::warn!(%parent, message_id = %message, %error, "parent queue unreadable; thread input runs");
        None
    })
    .is_some_and(|queue| queue.held_sources().owed.contains(&message.get()))
}

pub fn left_for_remote_writer(data: &Data, channel: u64) -> bool {
    let Some(remote) = crate::services::tui_o::cutover::intake_route::unread_writer(
        data.provider.as_str(),
        channel,
    ) else {
        return false;
    };
    tracing::info!(%channel, owner = %remote.owner, "O input left unread for its remote writer");
    true
}

#[derive(Default)]
pub struct LiveBotRoles {
    command: Option<u64>,
    notify: Option<u64>,
}

impl LiveBotRoles {
    pub async fn resolve(shared: &SharedData) -> Self {
        use crate::domain::bot_role::UtilityBotRole;

        let Some(registry) = shared.health_registry() else {
            return Self::default();
        };
        Self {
            command: registry.utility_bot_user_id(UtilityBotRole::Command).await,
            notify: registry.utility_bot_user_id(UtilityBotRole::Notify).await,
        }
    }

    pub fn with_allowed<'a>(&self, allowed: &'a [u64]) -> TurnBotIds<'a> {
        TurnBotIds {
            allowed,
            command: self.command,
            notify: self.notify,
        }
    }
}

pub async fn permits_sender(
    data: &Data,
    traced_message: u64,
    message: &TurnMessage<'_>,
    current_bot_id: u64,
    roles: &LiveBotRoles,
) -> Option<(DiscordBotSettings, bool)> {
    use crate::logging::intake_stage::{self, Span};
    let policy = Span::start(traced_message, "message_policy");
    let settings_snapshot =
        intake_stage::lock_wait("gate_settings_lock", data.shared.settings.read())
            .await
            .clone();
    let bot_ids = roles.with_allowed(&settings_snapshot.allowed_bot_ids);
    let known_sender = bot_ids.is_known_sender(message.author.get());
    if let Some(reason) = turn_message_rejection(
        message,
        Some(current_bot_id),
        data.shared.known_slash_commands.get().filter(|_| {
            !crate::services::chat::actions::text_command_match::is_text_command(message.content)
        }),
        bot_ids,
    ) {
        policy.finish("rejected");
        tracing::info!(
            ?reason,
            message_id = message.message.get(),
            channel_id = message.channel.get(),
            "skipping Discord message before turn intake"
        );
        return None;
    }
    policy.finish("accepted");
    intake_stage::mark(traced_message, "intake", None);
    if !known_sender && (message.author_is_bot || bot_ids.notify == Some(message.author.get())) {
        return None;
    }
    Some((settings_snapshot, known_sender))
}

#[allow(clippy::too_many_arguments)]
pub async fn resolve_automatic_input(
    receiver: &Data,
    selected: &Data,
    io: &TurnIo,
    observation: &session_runtime::IntakeChannelObservation,
    roles: &LiveBotRoles,
    message: &TurnMessage<'_>,
    bot_id: Option<u64>,
    parse_text: impl FnOnce(&str) -> (bool, bool),
    position: Option<&mut IntakePosition<'_>>,
) -> Result<Option<crate::services::chat::models::auto::ConversationRoute>, Error> {
    use crate::services::chat::models::auto::{ConversationInput, Opener, resolve_conversation};
    use crate::services::tui_o::ownership::GatewayOwnership;
    let GatewayOwnership::Owned { epoch } = receiver.shared.receiver_gate.current() else {
        return Ok(None);
    };
    if !message.human_origin {
        return Ok(None);
    }
    let (without_alert, _) = crate::domain::outbound::alert_origin::strip_operational_alert_origin(
        message.content.trim(),
    );
    let (text, monitor) = crate::services::chat::turn_admission::strip_monitor_auto_turn_origin(
        without_alert.as_ref(),
    );
    let text = text.trim();
    let (is_command, mentioned) = parse_text(text);
    if monitor || is_command || (text.is_empty() && !message.has_attachments) {
        return Ok(None);
    }
    let channel = message.channel;
    let parent = observation.effective_channel_id();
    let Some(pool) = selected.shared.pg_pool.as_ref() else {
        return Ok(None);
    };
    let user = message.author;
    let required = {
        let settings = selected.shared.settings.read().await;
        let bot_ids = roles.with_allowed(&settings.allowed_bot_ids);
        if !crate::services::chat::settings::user_is_authorized(&settings, user.get())
            || turn_message_rejection(
                message,
                bot_id,
                selected.shared.known_slash_commands.get(),
                bot_ids,
            )
            .is_some()
            || observation
                .validate(&selected.provider, &settings, Some(false))
                .is_err()
            || should_skip_for_missing_required_mention(
                &settings.require_mention_channel_ids,
                parent,
                mentioned,
            )
        {
            return Ok(None);
        }
        settings
            .require_mention_channel_ids
            .iter()
            .any(|id| *id == 0 || *id == parent.get())
    };
    if !crate::db::agents::auto_channel_mode(pool, channel.get(), parent.get()).await? {
        return Ok(None);
    }
    let Some(binding) = crate::services::chat::settings::direct_role_binding(parent, None) else {
        return Ok(None);
    };
    if !matches!(
        session_runtime::resolve_intake_channel_binding_status(io, &receiver.provider, observation)
            .await,
        RuntimeChannelBindingStatus::Owned
    ) {
        return Ok(None);
    }
    if crate::db::turns::discord_input_recorded(pool, channel.get(), message.message.get()).await? {
        return Ok(None);
    }
    let Some(registry) = selected.shared.health_registry() else {
        return Ok(None);
    };
    let result = resolve_conversation(
        pool,
        &registry,
        ConversationInput {
            channel,
            parent,
            usual: &selected.provider,
            agent: &binding.role_id,
            text: if message.forwarded { "" } else { text },
            same_provider_only: required,
            opener: Opener::Person {
                actor: user,
                message_id: message.message.get(),
                receiver_epoch: (receiver.shared.receiver_gate.as_ref(), epoch),
            },
        },
    )
    .await?;
    if let crate::services::chat::models::auto::ConversationRoute::Assigned(choice) = &result
        && choice.provider != selected.provider
    {
        if let Some(position) = position {
            position.release_route();
        }
        if let Err(reason) = receiver.complete_channel_switch(channel).await {
            let _ = receiver
                .shared
                .say(channel, &reason.to_string(), false)
                .await;
        }
    }
    Ok(Some(result))
}

fn session_has_usable_path(session: Option<&session_runtime::DiscordSession>) -> bool {
    session
        .and_then(|session| session.current_path.as_deref())
        .is_some_and(|path| !path.trim().is_empty())
}

async fn has_direct_runtime_session(
    data: &Data,
    channel_id: ChannelId,
    effective_channel_id: ChannelId,
) -> bool {
    let core = data.shared.core.lock().await;
    session_has_usable_path(core.sessions.get(&channel_id))
        || (effective_channel_id != channel_id
            && session_has_usable_path(core.sessions.get(&effective_channel_id)))
}

pub async fn can_route_unbound_direct_session(
    data: &Data,
    io: &TurnIo,
    channel_id: ChannelId,
    effective_channel_id: ChannelId,
) -> bool {
    if has_direct_runtime_session(data, channel_id, effective_channel_id).await {
        return true;
    }

    session_runtime::auto_restore_session_force(&data.shared, channel_id, io).await;
    if effective_channel_id != channel_id {
        session_runtime::auto_restore_session_force(&data.shared, effective_channel_id, io).await;
    }

    has_direct_runtime_session(data, channel_id, effective_channel_id).await
}

pub async fn available_source(
    data: &Data,
    channel_id: ChannelId,
    effective_channel_id: ChannelId,
    original: MessageId,
    message: u64,
    stop: bool,
) -> Result<bool, Error> {
    let parent = (effective_channel_id != channel_id).then_some(effective_channel_id);
    let source = Span::start(message, "source_proof");
    let taken = crate::services::chat::input::busy_send::already_taken(
        &data.provider,
        channel_id,
        parent,
        original,
    );
    source.finish(if taken { "already_taken" } else { "available" });
    if taken {
        return Ok(false);
    }
    Ok(match &data.shared.pg_pool {
        Some(pool) if !stop => {
            !crate::db::turns::discord_input_recorded(pool, channel_id.get(), original.get())
                .await?
        }
        _ => true,
    })
}

pub async fn requires_attachment_binding_check(
    data: &Data,
    io: &TurnIo,
    receiver: &ProviderKind,
    observation: &session_runtime::IntakeChannelObservation,
    channel_id: ChannelId,
    original: MessageId,
    has_attachments: bool,
) -> Option<bool> {
    let effective_channel_id = observation.effective_channel_id();
    let binding = Span::start(original.get(), "policy_binding");
    let status =
        session_runtime::resolve_intake_channel_binding_status(io, receiver, observation).await;
    binding.finish(match status {
        RuntimeChannelBindingStatus::Owned => "owned",
        RuntimeChannelBindingStatus::Unowned => "unowned",
        RuntimeChannelBindingStatus::Unknown => "unknown",
    });
    match status {
        RuntimeChannelBindingStatus::Owned => {}
        RuntimeChannelBindingStatus::Unowned => {
            if has_attachments {
                return Some(true);
            } else if can_route_unbound_direct_session(data, io, channel_id, effective_channel_id)
                .await
            {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::info!(
                    "  [{ts}] ↪ BINDING-GUARD: allowing unbound channel {} (effective {}) because a direct session exists",
                    channel_id,
                    effective_channel_id
                );
            } else {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::info!(
                    "  [{ts}] ⏭ BINDING-GUARD: skipping message {} in unbound channel {} (effective {})",
                    original,
                    channel_id,
                    effective_channel_id
                );
                return None;
            }
        }
        RuntimeChannelBindingStatus::Unknown => {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::warn!(
                "  [{ts}] ⏭ BINDING-GUARD: skipping message {} because channel binding lookup failed for {} (effective {})",
                original,
                channel_id,
                effective_channel_id
            );
            return None;
        }
    }

    Some(false)
}

pub async fn authorize_live(
    data: &Data,
    channel_id: ChannelId,
    original: MessageId,
    message: u64,
    user_id: UserId,
    user_name: &str,
    is_allowed_bot: bool,
) -> bool {
    let auth = Span::start(message, "auth");
    let authorized =
        is_allowed_bot || settings::check_auth(user_id, user_name, &data.shared, &data.token).await;
    auth.finish(if is_allowed_bot {
        "allowed_automation"
    } else if authorized {
        "authorized"
    } else {
        "rejected"
    });
    if !authorized {
        return false;
    }
    if !is_allowed_bot {
        crate::services::chat::input::dispatch::local_turn::received(
            data.shared.pg_pool.as_ref(),
            channel_id,
            original,
        )
        .await;
    }
    true
}

#[cfg(test)]
#[path = "queue_effects/duplicate_repair_interleaving_tests"]
mod duplicate_repair_interleaving_tests {
    use std::time::Instant;

    use super::*;
    use crate::domain::ids::UserId;
    use crate::domain::provider::ProviderKind;
    use crate::services::turn_orchestrator::InterventionMode;
    use crate::services::turn_orchestrator::SourceMessageQueuedGeneration;

    fn queued_intervention(
        message_id: MessageId,
        source_message_ids: Vec<MessageId>,
        generation: u64,
    ) -> Intervention {
        let source_message_queued_generations = source_message_ids
            .iter()
            .copied()
            .map(|source_id| SourceMessageQueuedGeneration::user_instruction(source_id, generation))
            .collect();
        Intervention {
            author_id: UserId::new(455_400_000_000_210),
            author_is_bot: false,
            message_id,
            queued_generation: generation,
            source_message_ids,
            source_message_queued_generations,
            source_text_segments: Vec::new(),
            text: "restart duplicate repair".to_string(),
            mode: InterventionMode::Soft,
            created_at: Instant::now(),
            reply_context: None,
            has_reply_boundary: false,
            merge_consecutive: false,
            pending_uploads: Vec::new(),
        }
    }

    fn reaction_is_present(shared: &SharedData, message_id: MessageId, emoji: char) -> bool {
        shared
            .turn_view_reconciler
            .ops()
            .into_iter()
            .filter(|op| op.target.message_id == message_id && op.emoji == emoji)
            .fold(false, |_, op| op.add)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn generation_restart_duplicate_repair_converges_with_stored_queue_exit_owner() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        const QUEUED_GENERATION: u64 = 71;
        const RESTARTED_GENERATION: u64 = 72;
        let mut shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
        Arc::get_mut(&mut shared)
            .expect("unshared test state")
            .restart
            .current_generation = RESTARTED_GENERATION;
        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(455_400_000_000_211);
        let message_id = MessageId::new(455_400_000_000_212);
        let merged_head_id = MessageId::new(455_400_000_000_213);
        let source_generations = vec![
            SourceMessageQueuedGeneration::user_instruction(message_id, QUEUED_GENERATION),
            SourceMessageQueuedGeneration::user_instruction(merged_head_id, QUEUED_GENERATION),
        ];

        let mailbox = shared.mailbox(channel_id);
        mailbox
            .v2_ensure_channel(&shared.queue_persistence_context(&provider), channel_id)
            .await
            .unwrap();
        let original = queued_intervention(
            merged_head_id,
            vec![message_id, merged_head_id],
            QUEUED_GENERATION,
        );
        let input = crate::services::chat::queue::input_owner::ingress::original(
            &provider, channel_id, None, &original,
        )
        .unwrap();
        assert!(matches!(
            input.admit(&mailbox).await,
            crate::services::chat::queue::input_owner::admission::Admission::Accepted(_)
        ));
        let duplicate = mailbox_enqueue_intervention(
            &shared,
            &provider,
            channel_id,
            queued_intervention(message_id, vec![message_id], RESTARTED_GENERATION),
        )
        .await;
        assert_eq!(
            duplicate.refusal_reason,
            Some(crate::services::turn_orchestrator::EnqueueRefusalReason::SourceIdAlreadyQueued),
            "the G+1 delivery must take the duplicate-repair path for merged non-head M"
        );
        assert_eq!(mailbox.snapshot().await.queue_depth(), 1);
        crate::services::chat::marks::note_intake_queue_marker_added(
            &shared,
            channel_id,
            message_id,
            QUEUED_GENERATION,
            crate::services::chat::queue_reactions::QUEUE_STANDALONE_PENDING_REACTION,
            "test_seed_generation_g_queue_marker",
        )
        .await;

        let repaired = repair_queued_source_pending_reaction_from_mailbox(
            &shared,
            channel_id,
            message_id,
            IntakeQueuePendingReactionPolicy::QueueState,
        )
        .await;
        assert_eq!(
            repaired,
            Some(PendingReactionRepair {
                emoji: '📬',
                delivered: true,
            })
        );

        crate::services::chat::queue_marker::start_and_drain_kickoff_markers(
            &shared,
            channel_id,
            merged_head_id,
            &source_generations,
        )
        .await;

        assert!(
            !reaction_is_present(&shared, message_id, '📬'),
            "a G+1 duplicate repair must remain removable by the queue entry's stored generation G"
        );
    }
}
