use super::*;
use crate::services::chat::input::queue_effects as execution;
use crate::services::chat::turn_admission as policy;
use chat::ids::is_forwarded;
use ids::{content_has_explicit_user_mention, turn_message};

pub(super) use execution::{IntakePosition, LiveBotRoles, left_for_remote_writer};
use policy::{TurnBotIds, TurnMessageRejection};

pub(super) fn enter<'a>(data: &'a Data, event: &serenity::FullEvent) -> Option<IntakePosition<'a>> {
    let serenity::FullEvent::Message {
        new_message: message,
    } = event
    else {
        return None;
    };
    if !policy::tracks_live_position(
        message.guild_id.is_some(),
        is_forwarded(message),
        &message.content,
        data.shared.known_slash_commands.get(),
        crate::services::chat::actions::text_command_match::is_text_command(message.content.trim()),
    ) {
        return None;
    }
    let order = &data.shared.dispatch.live_intakes;
    let channel = ids::channel_id(message.channel_id);
    let message = ids::message_id(message.id);
    Some(IntakePosition::enter(order, channel, message))
}

pub fn turn_message_rejection(
    message: &serenity::Message,
    current_bot_id: Option<u64>,
    known_slash_commands: Option<&std::collections::HashSet<String>>,
    bot_ids: TurnBotIds<'_>,
) -> Option<TurnMessageRejection> {
    policy::turn_message_rejection(
        &turn_message(message),
        current_bot_id,
        known_slash_commands,
        bot_ids,
    )
}

pub fn should_skip_for_missing_required_mention(
    settings: &DiscordBotSettings,
    effective_channel_id: ChannelId,
    content: &str,
    bot_user_id: impl Into<Option<serenity::UserId>>,
) -> bool {
    policy::should_skip_for_missing_required_mention(
        &settings.require_mention_channel_ids,
        effective_channel_id,
        bot_user_id
            .into()
            .is_some_and(|id| content_has_explicit_user_mention(content, id)),
    )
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
    policy::should_admit_turn_message(bot_ids, &turn_message(message))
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
    let bot_id = crate::services::chat::outbound::bot_http::context(&selected.shared.http)
        .map(|ctx| ctx.cache.current_user().id)
        .or_else(|| (receiver.provider == selected.provider).then(|| ctx.cache.current_user().id));
    execution::resolve_automatic_input(
        receiver,
        selected,
        &turn_io(&ctx.http),
        observation,
        roles,
        &turn_message(message),
        bot_id.map(|id| id.get()),
        |text| {
            let command = strip_leading_bot_mention(text);
            (
                crate::services::chat::actions::text_command_match::is_text_command(&command),
                bot_id.is_some_and(|id| content_has_explicit_user_mention(text, id)),
            )
        },
        position,
    )
    .await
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
