//! Admission predicates for Discord live intake and history recovery.
//!
//! ## What the #5034 gate does not guarantee
//!
//! The dual review of #5034 (PR #5136, merge commit
//! `5c4a6cd04c25cc8c6524c54d7e929d6aebf07367`) declared four areas that the
//! operational-alert / attachment-provenance work deliberately left out of
//! scope. Issue #5137 moved that declaration out of the review report and into
//! the repository; this comment is the canonical copy. Line numbers are as of
//! this commit.
//!
//! 1. The announce HTTP fallback is a different producer. When notify
//!    resolution fails, `monitoring_status::resolve_status_http`
//!    (`src/services/discord/monitoring_status.rs:241`, announce fallback at
//!    `:249`) hands the announce bot's HTTP client to
//!    `MonitoringOutboundClient::post_message` (`:36`), which posts the panel
//!    with no provenance marker. Marker-based rejection is inert for that path.
//! 2. There is no retroactive cleanup. Announce alerts posted or queued before
//!    this gate shipped are not revisited; only text presented at intake is
//!    inspected.
//! 3. The direct watchdog pre-alert length path is uninstrumented. A long
//!    persisted field plus the marker can exceed Discord's limit: the literal
//!    `[origin=operational_alert]` is 26 UTF-8 bytes encoded as eight
//!    zero-width scalars per byte, i.e. 208 characters
//!    (`src/domain/outbound/alert_origin.rs:6` and `:11`). The attachment
//!    branch of `formatting::delivery::build_attachment_inline`
//!    (`src/services/discord/formatting/delivery.rs:314`, note at `:349`) has
//!    no second inline fallback, so a length rejection propagates unchanged.
//!    No bounded fixture measures that path.
//! 4. The marker is not an authentication boundary. It is plain message text
//!    prepended by `domain::outbound::alert_origin::prepend_operational_alert_origin`
//!    (`src/domain/outbound/alert_origin.rs:28`), not signed metadata, so
//!    any sender who can author in the channel can forge or omit it.

use super::*;

const MSG_DEDUP_TTL: std::time::Duration = std::time::Duration::from_secs(60);

type DuplicateStamp = (std::time::Instant, bool);
type MessageDigests = dashmap::DashMap<String, DuplicateStamp>;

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
            entry.insert((now, thread));
            Err(Arrival::First)
        }
        Entry::Occupied(mut entry) => {
            let seen = *entry.get();
            if now.duration_since(seen.0) >= MSG_DEDUP_TTL {
                entry.insert((now, thread));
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
    message: serenity::MessageId,
    parent: Option<serenity::ChannelId>,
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
    let taken = owns || !super::busy_inject::thread_may_take(provider, parent, message);
    entry.insert((now, true));
    if taken {
        Arrival::ParentOwns
    } else {
        Arrival::Promoted
    }
}

pub(super) async fn parent_owns_message(
    shared: &SharedData,
    parent: Option<serenity::ChannelId>,
    message: serenity::MessageId,
) -> bool {
    let Some(parent) = parent else { return false };
    let read = crate::logging::intake_stage::Span::start(message.get(), "dedup_actor");
    let snapshot = mailbox_snapshot(shared, parent).await;
    let owns = snapshot.active_user_message_id == Some(message)
        || snapshot
            .intervention_queue
            .iter()
            .any(|item| item.message_id == message || item.source_message_ids.contains(&message));
    read.finish(if owns { "parent_owned" } else { "not_owned" });
    owns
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

pub(super) fn o_destination(channel: serenity::ChannelId) -> bool {
    crate::services::tui_o::cutover::boot_snapshot().is_some_and(|snapshot| {
        snapshot.channels().contains(&channel.get()) || snapshot.child(channel.get()).is_some()
    })
}

#[derive(Debug)]
pub(in crate::services::discord) enum TurnMessageRejection {
    SystemKind,
    SelfAuthored,
    RegisteredSlash,
    HumanMention { single_target: bool },
}

#[derive(Clone, Copy, Default)]
pub(in crate::services::discord) struct TurnBotIds<'a> {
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

        let Some(registry) = health::registry_for(shared) else {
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
    pub(in crate::services::discord) fn is_known_sender(self, id: u64) -> bool {
        self.allowed.contains(&id) || self.command == Some(id)
    }

    fn is_known_target(self, id: u64) -> bool {
        self.is_known_sender(id) || self.notify == Some(id)
    }
}

/// Applies the same raw Discord message policy before live delivery or recovery.
pub(in crate::services::discord) fn turn_message_rejection(
    message: &serenity::Message,
    current_bot_id: Option<u64>,
    known_slash_commands: Option<&std::collections::HashSet<String>>,
    bot_ids: TurnBotIds<'_>,
) -> Option<TurnMessageRejection> {
    use super::serenity::model::channel::MessageType::{InlineReply, Regular};
    if !matches!(message.kind, Regular | InlineReply) {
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

pub(super) fn should_skip_for_missing_required_mention(
    settings: &DiscordBotSettings,
    effective_channel_id: serenity::ChannelId,
    content: &str,
    bot_user_id: serenity::UserId,
) -> bool {
    settings
        .require_mention_channel_ids
        .contains(&effective_channel_id.get())
        && !content_has_explicit_user_mention(content, bot_user_id)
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

/// Admission decision at the live-intake queue boundary, evaluated before any
/// queue branch.
///
/// Scope, not a broader guarantee: this is `is_allowed_turn_sender` combined
/// with `has_non_turn_provenance`. `is_allowed_turn_sender` already rejects
/// operational-alert provenance on its announce and allowed-bot branches, so
/// on those branches the only admission additionally suppressed here is
/// monitor-origin marked text; the alert term is repeated at this outer
/// boundary to keep that rejection explicit rather than to originate it. Its
/// human branch admits either literal, which the combined check then
/// suppresses.
///
/// The decision reads message text only: it neither authenticates the marker
/// nor reaches producers that never attach one. See the module-level
/// non-guarantee list.
pub(super) fn should_admit_turn_message(
    bot_ids: TurnBotIds<'_>,
    message: &serenity::Message,
) -> bool {
    let text = message.content.trim();
    crate::services::discord::turn_admission::is_allowed_turn_sender(
        bot_ids.allowed,
        bot_ids.command,
        message.author.id.get(),
        message.author.bot,
        text,
    ) && !crate::services::discord::turn_admission::has_non_turn_provenance(text)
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

#[cfg(test)]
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
        use crate::services::cluster::intake_turn::IntakePromptOrigin;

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
                IntakePromptOrigin::from_discord_message(&message).verified_human(),
                expected
            );
        }
    }
}
