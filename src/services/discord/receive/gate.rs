use super::*;
use crate::inbound::turn_message;
use crate::services::chat::input::queue_effects as execution;
use crate::services::chat::turn_admission as policy;
use chat::ids::is_forwarded;
use ids::content_has_explicit_user_mention;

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

#[cfg(test)]
mod inbound_tests {
    #[cfg(unix)]
    use crate::domain::ids::{ChannelId, MessageId};
    #[cfg(unix)]
    use crate::inbound::{build_reply_context, thread_starter_context};
    #[cfg(unix)]
    use poise::serenity_prelude as serenity;
    #[cfg(unix)]
    use std::{sync::atomic::Ordering, time::Duration};

    #[cfg(unix)]
    #[tokio::test]
    async fn explicit_reply_quotes_the_target_even_before_clear_pg() -> anyhow::Result<()> {
        use crate::db::session_transcripts::{
            clear_fence_pg_tests::CLEARED, record_recent_context_boundary,
        };
        use crate::services::chat::terminal::relay_e2e::discord_mock as mock;
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let channel = ChannelId::new(mock::CHANNEL_ID);
        let pg = Some(&pool);
        record_recent_context_boundary(pg, &channel.to_string(), &CLEARED).await?;
        let old = mock::CHANNEL_ID + 1;
        let new = (chrono::Utc::now().timestamp_millis() as u64 + 60_000 - 1_420_070_400_000) << 22;
        let state = mock::DiscordMockState::new();
        state.seed_history_message(mock::history_message_json(old, "cleared-walnut", false));
        state.seed_history_message(mock::history_message_json(new - 1, "late-before", true));
        state.seed_history_message(mock::history_message_json(new, "fresh-apricot", false));
        let (proxy, gateway, server) = mock::start(state).await;
        let ctx = mock::serenity_context(proxy, gateway).await;
        let reply = |target, bot| -> serde_json::Result<serenity::Message> {
            let mut message = mock::history_message_json(new + 2, "current", false);
            message["message_reference"] = serde_json::json!({
                "type":0, "channel_id":channel.to_string(), "message_id":format!("{target}")
            });
            message["referenced_message"] = mock::history_message_json(target, "target", bot);
            serde_json::from_value(message)
        };
        let quote = |msg| build_reply_context(&ctx.http, channel, msg);
        let old_reply = reply(old, false)?;
        let original = quote(&old_reply).await.unwrap();
        assert!(original.contains("target"), "{original}");
        let card = reply(new + 1, true)?;
        let text = quote(&card).await.unwrap();
        assert!(
            text.contains("target") && text.contains("fresh-apricot"),
            "selected notification missing: {text}"
        );
        assert!(
            text.contains("cleared-walnut") && text.contains("late-before"),
            "{text}"
        );
        let mut stale = reply(new + 1, true)?;
        stale.referenced_message.as_mut().unwrap().message_reference =
            old_reply.message_reference.clone();
        let quoted = quote(&stale).await.unwrap();
        assert!(quoted.contains("target"), "{quoted}");
        server.abort();
        pool.close().await;
        db.drop().await;
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_message_that_opened_a_thread_is_quoted_and_a_missing_one_is_skipped() {
        use crate::services::chat::terminal::relay_e2e::discord_mock;
        let parent = ChannelId::new(discord_mock::CHANNEL_ID);
        let thread = ChannelId::new(parent.get() + 1_000);
        let input = MessageId::new(parent.get() + 2_000);
        let mock = discord_mock::DiscordMockState::new();
        mock.add_thread(thread.get(), parent.get());
        let (proxy, gateway, server) = discord_mock::start(mock.clone()).await;
        let ctx = discord_mock::serenity_context(proxy, gateway).await;
        ctx.cache.set_max_messages(8);
        let context = |id| thread_starter_context(&ctx.http, Some(&ctx.cache), parent, id, input);
        assert_eq!(context(thread).await, None);
        let unanswered = mock.unhandled.lock().unwrap().clone();
        assert!(unanswered.is_empty(), "{unanswered:?}");
        let titled = ChannelId::new(parent.get() + 1_001);
        let mut created =
            discord_mock::history_message_json(titled.get(), "the thread title", false);
        created["type"] = 18.into();
        mock.seed_history_message(created);
        assert_eq!(context(titled).await, None);
        let notice = ChannelId::new(parent.get() + 1_002);
        let mut card = discord_mock::history_message_json(notice.get(), "", true);
        let text = "하루가 지나 글 1건을 처리하지 못했어요. 필요하면 다시 보내 주세요.";
        card["embeds"] = serde_json::json!([{
            "type":"rich", "title":"입력 만료", "color":0x3498DB, "description":text
        }]);
        mock.seed_history_message(card);
        let quote = context(notice).await.unwrap();
        assert!(quote.contains(text), "{quote}");
        mock.seed_history_message(discord_mock::history_message_json(
            thread.get(),
            "the login page is broken",
            false,
        ));
        mock.stall_message_read
            .store(thread.get(), Ordering::SeqCst);
        let slow = context(thread);
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(3), slow)
                .await
                .expect("a stalled starter must not block the turn"),
            None
        );
        assert_eq!(mock.stall_message_read.load(Ordering::SeqCst), 0);
        let quoted = context(thread).await.unwrap();
        assert!(
            quoted.contains("Author: queue-user\nContent: the login page is broken"),
            "{quoted}"
        );
        mock.stall_message_read
            .store(thread.get(), Ordering::SeqCst);
        assert_eq!(context(thread).await.as_deref(), Some(quoted.as_str()));
        assert_eq!(mock.stall_message_read.load(Ordering::SeqCst), thread.get());
        server.abort();
    }
}
