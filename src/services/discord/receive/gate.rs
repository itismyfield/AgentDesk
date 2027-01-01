use super::*;

const MSG_DEDUP_TTL: std::time::Duration = std::time::Duration::from_secs(60);

use crate::services::chat::shared_state::{IntakeStamp as DuplicateStamp, LiveIntakes};
use tokio::sync::watch;
type MessageDigests = dashmap::DashMap<String, DuplicateStamp>;

pub(super) struct IntakePosition<'a> {
    order: &'a LiveIntakes,
    channel: ChannelId,
    message: MessageId,
    done: watch::Sender<()>,
    routing: bool,
}

impl<'a> IntakePosition<'a> {
    pub(super) fn enter(data: &'a Data, event: &serenity::FullEvent) -> Option<Self> {
        let serenity::FullEvent::Message {
            new_message: message,
        } = event
        else {
            return None;
        };
        if message.guild_id.is_none()
            || should_skip_registered_slash_message(
                &message.content,
                data.shared.known_slash_commands.get(),
            )
            || (!is_forwarded(message)
                && crate::services::chat::actions::is_text_command(message.content.trim()))
        {
            return None;
        }
        let order = &data.shared.dispatch.live_intakes;
        let channel = ids::channel_id(message.channel_id);
        let message = ids::message_id(message.id);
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
        Some(Self {
            order,
            channel,
            message,
            done,
            routing: false,
        })
    }

    pub(super) fn receives(
        &self,
        parent: ChannelId,
        name: Option<&str>,
        provider: &ProviderKind,
    ) -> bool {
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

    pub(super) async fn route(&mut self) {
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

    pub(super) fn release_route(&mut self) -> bool {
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
pub(super) enum Arrival {
    First,
    Promoted,
    ParentOwns,
    Duplicate,
    Changed,
}

pub(super) fn sweep_message_ids(entries: &MessageDigests, now: std::time::Instant) {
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

pub(super) async fn admit_message_id(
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

pub(super) async fn parent_owns_message(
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

pub(super) fn left_for_remote_writer(data: &Data, channel: u64) -> bool {
    let Some(remote) = crate::services::tui_o::cutover::intake_route::unread_writer(
        data.provider.as_str(),
        channel,
    ) else {
        return false;
    };
    tracing::info!(%channel, owner = %remote.owner, "O input left unread for its remote writer");
    true
}

#[derive(Debug)]
pub(in crate::services::chat) enum TurnMessageRejection {
    SystemKind,
    SelfAuthored,
    RegisteredSlash,
    HumanMention { single_target: bool },
}

#[derive(Clone, Copy, Default)]
pub(in crate::services::chat) struct TurnBotIds<'a> {
    pub allowed: &'a [u64],
    pub command: Option<u64>,
    pub notify: Option<u64>,
}

#[derive(Default)]
pub(super) struct LiveBotRoles {
    command: Option<u64>,
    notify: Option<u64>,
}

impl LiveBotRoles {
    pub(super) async fn resolve(shared: &SharedData) -> Self {
        use crate::domain::bot_role::UtilityBotRole;

        let Some(registry) = shared.health_registry() else {
            return Self::default();
        };
        Self {
            command: registry.utility_bot_user_id(UtilityBotRole::Command).await,
            notify: registry.utility_bot_user_id(UtilityBotRole::Notify).await,
        }
    }

    pub(super) fn with_allowed<'a>(&self, allowed: &'a [u64]) -> TurnBotIds<'a> {
        TurnBotIds {
            allowed,
            command: self.command,
            notify: self.notify,
        }
    }
}

impl TurnBotIds<'_> {
    pub(in crate::services::chat) fn is_known_sender(self, id: u64) -> bool {
        self.allowed.contains(&id) || self.command == Some(id)
    }

    fn is_known_target(self, id: u64) -> bool {
        self.is_known_sender(id) || self.notify == Some(id)
    }
}

pub(in crate::services::chat) fn turn_message_rejection(
    message: &serenity::Message,
    current_bot_id: Option<u64>,
    known_slash_commands: Option<&std::collections::HashSet<String>>,
    bot_ids: TurnBotIds<'_>,
) -> Option<TurnMessageRejection> {
    use super::serenity::model::channel::MessageType::{InlineReply, Regular};
    if !matches!(message.kind, Regular | InlineReply)
        || (message.interaction_metadata.is_some()
            && bot_ids.command == Some(message.author.id.get()))
    {
        return Some(TurnMessageRejection::SystemKind);
    }
    if Some(message.author.id.get()) == current_bot_id {
        return Some(TurnMessageRejection::SelfAuthored);
    }
    if should_skip_registered_slash_message(&message.content, known_slash_commands) {
        return Some(TurnMessageRejection::RegisteredSlash);
    }
    let reply = message.referenced_message.as_ref().map(|m| &m.author);
    let mut people = message.mentions.iter().chain(reply).filter(|user| {
        let id = user.id.get();
        !user.bot
            && user.id != message.author.id
            && Some(id) != current_bot_id
            && !bot_ids.is_known_target(id)
    });
    let first = people.next()?;
    Some(TurnMessageRejection::HumanMention {
        single_target: people.all(|user| user.id == first.id),
    })
}

pub(super) fn content_has_explicit_user_mention(content: &str, user_id: serenity::UserId) -> bool {
    let raw_id = user_id.get();
    content.contains(&format!("<@{raw_id}>")) || content.contains(&format!("<@!{raw_id}>"))
}

pub(in crate::services::chat) fn is_forwarded(message: &serenity::Message) -> bool {
    !message.message_snapshots.is_empty()
        || message
            .message_reference
            .as_ref()
            .is_some_and(|reference| reference.kind == serenity::MessageReferenceKind::Forward)
}

pub(in crate::services::chat) fn forwarded_message(
    message: &serenity::Message,
) -> Option<Box<serenity::Message>> {
    if !is_forwarded(message) {
        return None;
    }
    let mut input = Box::new(message.clone());
    if !input.content.trim().is_empty() {
        input.content.push_str("\n\n");
    }
    input.content.push_str("[전달한 글]");
    let mut readable = false;
    for snapshot in &mut input.message_snapshots {
        let text =
            crate::services::chat::http::visible_text(&snapshot.content, &snapshot.embeds).trim();
        readable |= !text.is_empty() || !snapshot.attachments.is_empty();
        for line in text.lines() {
            input.content.push_str("\n> ");
            input.content.push_str(line);
        }
        input.attachments.append(&mut snapshot.attachments);
    }
    if !readable {
        input.content.push_str(
            " Discord가 본문이나 첨부를 제공하지 않아 읽을 수 없다고 한 줄로 알려 주세요.",
        );
    }
    Some(input)
}

pub(in crate::services::chat) fn should_skip_for_missing_required_mention(
    settings: &DiscordBotSettings,
    effective_channel_id: ChannelId,
    content: &str,
    bot_user_id: impl Into<Option<serenity::UserId>>,
) -> bool {
    settings
        .require_mention_channel_ids
        .iter()
        .any(|&id| id == 0 || id == effective_channel_id.get())
        && !bot_user_id
            .into()
            .is_some_and(|id| content_has_explicit_user_mention(content, id))
}

pub(super) fn strip_leading_bot_mention(text: &str) -> String {
    static BOT_MENTION_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^<@!?\d+>\s*").expect("static bot-mention regex is valid")
    });
    BOT_MENTION_RE.replace(text, "").to_string()
}

pub(super) fn should_start_attachment_only_turn(text: &str, saved_attachment_count: usize) -> bool {
    saved_attachment_count > 0 && strip_leading_bot_mention(text).trim().is_empty()
}

pub(super) fn should_admit_turn_message(
    bot_ids: TurnBotIds<'_>,
    message: &serenity::Message,
) -> bool {
    let text = message.content.trim();
    crate::services::chat::turn_admission::is_allowed_turn_sender(
        bot_ids.allowed,
        bot_ids.command,
        message.author.id.get(),
        message.author.bot,
        text,
    ) && !crate::services::chat::turn_admission::has_non_turn_provenance(text)
}

fn should_skip_registered_slash_message(
    content: &str,
    known_slash_commands: Option<&std::collections::HashSet<String>>,
) -> bool {
    if !content.starts_with('/') {
        return false;
    }

    let command_name = content[1..].split_whitespace().next().unwrap_or("");
    if command_name.is_empty() {
        return false;
    }

    known_slash_commands.is_some_and(|set| set.contains(command_name))
}

pub(super) async fn resolve_automatic_input(
    receiver: &Data,
    selected: &Data,
    ctx: &serenity::Context,
    observation: &session_runtime::IntakeChannelObservation,
    roles: &LiveBotRoles,
    message: &serenity::Message,
    position: Option<&mut IntakePosition<'_>>,
) -> Result<Option<crate::services::chat::models::auto::ConversationRoute>, Error> {
    use crate::services::chat::models::auto::{ConversationInput, Opener, resolve_conversation};
    use crate::services::tui_o::ownership::GatewayOwnership;
    let GatewayOwnership::Owned { epoch } = receiver.shared.receiver_gate.current() else {
        return Ok(None);
    };
    if !ids::prompt_origin(message).verified_human() {
        return Ok(None);
    }
    let (without_alert, _) = crate::domain::outbound::alert_origin::strip_operational_alert_origin(
        message.content.trim(),
    );
    let (text, monitor) = crate::services::chat::turn_admission::strip_monitor_auto_turn_origin(
        without_alert.as_ref(),
    );
    let text = text.trim();
    let command = strip_leading_bot_mention(text);
    if monitor
        || crate::services::chat::actions::is_text_command(&command)
        || (text.is_empty() && message.attachments.is_empty())
    {
        return Ok(None);
    }
    let channel = ids::channel_id(message.channel_id);
    let parent = observation.effective_channel_id();
    let Some(pool) = selected.shared.pg_pool.as_ref() else {
        return Ok(None);
    };
    let user = ids::user_id(message.author.id);
    let bot_id = crate::services::chat::outbound::bot_http::context(&selected.shared.http)
        .map(|ctx| ctx.cache.current_user().id)
        .or_else(|| (receiver.provider == selected.provider).then(|| ctx.cache.current_user().id));
    let required = {
        let settings = selected.shared.settings.read().await;
        let bot_ids = roles.with_allowed(&settings.allowed_bot_ids);
        if !crate::services::chat::settings::user_is_authorized(&settings, user.get())
            || turn_message_rejection(
                message,
                bot_id.map(|id| id.get()),
                selected.shared.known_slash_commands.get(),
                bot_ids,
            )
            .is_some()
            || observation
                .validate(&selected.provider, &settings, Some(false))
                .is_err()
            || should_skip_for_missing_required_mention(&settings, parent, text, bot_id)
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
        session_runtime::resolve_intake_channel_binding_status(
            &turn_io(&ctx.http),
            &receiver.provider,
            observation
        )
        .await,
        RuntimeChannelBindingStatus::Owned
    ) {
        return Ok(None);
    }
    if crate::db::turns::discord_input_recorded(pool, channel.get(), message.id.get()).await? {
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
            text: if is_forwarded(message) { "" } else { text },
            same_provider_only: required,
            opener: Opener::Person {
                actor: user,
                message_id: message.id.get(),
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

#[cfg(test)]
#[path = "gate/tests"]
mod tests {
    use super::*;

    #[test]
    fn registered_slash_and_human_mentions_apply_to_every_sender() {
        let commands = std::collections::HashSet::from(["clear".into(), "stop".into()]);
        let mut message = serenity::Message::default();
        message.kind = serenity::model::channel::MessageType::Regular;
        message.author.id = serenity::UserId::new(42);
        for (text, expected) in [
            ("/clear", true),
            ("/clear args", true),
            ("/stop", true),
            ("/clearance", false),
            ("/unregistered", false),
            (" /clear", false),
            ("/Clear", false),
            ("/", false),
            ("plain text", false),
        ] {
            message.content = text.into();
            message.author.bot = false;
            assert_eq!(
                turn_message_rejection(&message, None, Some(&commands), TurnBotIds::default())
                    .is_some(),
                expected,
                "{text}"
            );
            assert!(turn_message_rejection(&message, None, None, TurnBotIds::default()).is_none());
            message.author.bot = true;
            assert_eq!(
                turn_message_rejection(&message, None, Some(&commands), TurnBotIds::default())
                    .is_some(),
                expected
            );
        }
        let mut person = serenity::User::default();
        person.id = serenity::UserId::new(43);
        message.mentions.push(person);
        message.kind = serenity::model::channel::MessageType::InlineReply;
        assert!(matches!(
            turn_message_rejection(&message, None, None, TurnBotIds::default()),
            Some(TurnMessageRejection::HumanMention { .. })
        ));
        assert!(matches!(
            turn_message_rejection(&message, Some(42), None, TurnBotIds::default()),
            Some(TurnMessageRejection::SelfAuthored)
        ));
        message.author.bot = false;
        for bot_ids in [
            TurnBotIds {
                allowed: &[43],
                ..Default::default()
            },
            TurnBotIds {
                command: Some(43),
                ..Default::default()
            },
            TurnBotIds {
                notify: Some(43),
                ..Default::default()
            },
        ] {
            assert!(turn_message_rejection(&message, None, None, bot_ids).is_none());
        }
        assert!(matches!(
            turn_message_rejection(
                &message,
                None,
                None,
                TurnBotIds {
                    notify: Some(42),
                    ..Default::default()
                }
            ),
            Some(TurnMessageRejection::HumanMention {
                single_target: true
            })
        ));
        assert!(matches!(
            turn_message_rejection(&message, None, None, TurnBotIds::default()),
            Some(TurnMessageRejection::HumanMention {
                single_target: true
            })
        ));
        let mut referenced = serenity::Message::default();
        referenced.author = message.mentions.pop().unwrap();
        message.referenced_message = Some(Box::new(referenced));
        for bot in [false, true] {
            message.author.bot = bot;
            assert!(matches!(
                turn_message_rejection(&message, None, None, TurnBotIds::default()),
                Some(TurnMessageRejection::HumanMention {
                    single_target: true
                })
            ));
        }
        message.author.bot = false;
        message.kind = serenity::model::channel::MessageType::InlineReply;
        message.referenced_message.as_mut().unwrap().author = message.author.clone();
        assert!(turn_message_rejection(&message, None, None, TurnBotIds::default()).is_none());
        message.kind = serenity::model::channel::MessageType::ThreadCreated;
        assert!(matches!(
            turn_message_rejection(&message, None, None, TurnBotIds::default()),
            Some(TurnMessageRejection::SystemKind)
        ));

        use super::serenity::model::channel::MessageType;

        let mut message = serenity::Message::default();
        message.id = serenity::MessageId::new(940_000_007_290_501);
        message.channel_id = serenity::ChannelId::new(7_290_501);
        message.author.id = serenity::UserId::new(42);
        for (bot, system, webhook, kind, expected) in [
            (false, false, None, MessageType::Regular, true),
            (false, false, None, MessageType::InlineReply, true),
            (true, false, None, MessageType::Regular, false),
            (false, true, None, MessageType::Regular, false),
            (
                false,
                false,
                Some(serenity::WebhookId::new(7)),
                MessageType::Regular,
                false,
            ),
            (false, false, None, MessageType::ThreadCreated, false),
        ] {
            message.author.bot = bot;
            message.author.system = system;
            message.webhook_id = webhook;
            message.kind = kind;
            assert_eq!(
                crate::services::chat::ids::prompt_origin(&message).verified_human(),
                expected
            );
        }
    }
}
