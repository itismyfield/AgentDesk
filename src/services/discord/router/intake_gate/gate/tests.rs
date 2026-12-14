use agentdesk::router_test_support::intake_gate::gate::{
    ChannelId, DiscordBotSettings, Message, MessageType, TurnBotIds, TurnMessageRejection, User,
    UserId, UtilityIdentityForTest as UtilityBotUserIdResolution, incident_content,
    live_sender_excluded_from_human_preservation, prepend_operational_alert_origin,
    should_admit_turn_message, should_skip_for_missing_required_mention, turn_message_rejection,
};

#[test]
fn human_slash_policy_preserves_raw_text_and_bot_boundaries() {
    let commands = std::collections::HashSet::from(["clear".into(), "stop".into()]);
    let mut message = Message::default();
    message.kind = MessageType::Regular;
    message.author.id = UserId::new(42);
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
        assert!(
            turn_message_rejection(&message, None, Some(&commands), TurnBotIds::default())
                .is_none()
        );
    }
    let mut person = User::default();
    person.id = UserId::new(43);
    message.mentions.push(person);
    message.kind = MessageType::InlineReply;
    assert!(turn_message_rejection(&message, None, None, TurnBotIds::default()).is_none());
    assert!(matches!(
        turn_message_rejection(&message, Some(42), None, TurnBotIds::default()),
        Some(TurnMessageRejection::SelfAuthored)
    ));
    message.author.bot = false;
    for bot_ids in [
        TurnBotIds {
            announce: Some(42),
            ..Default::default()
        },
        TurnBotIds {
            allowed: &[43],
            ..Default::default()
        },
        TurnBotIds {
            announce: Some(43),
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
    message.kind = MessageType::ThreadCreated;
    assert!(matches!(
        turn_message_rejection(&message, None, None, TurnBotIds::default()),
        Some(TurnMessageRejection::SystemKind)
    ));
}

#[test]
fn live_human_preservation_requires_determinate_non_utility_identity() {
    let human_id = 4_247_301;

    assert!(!live_sender_excluded_from_human_preservation(
        &[],
        human_id,
        UtilityBotUserIdResolution::Unconfigured,
        UtilityBotUserIdResolution::Unconfigured,
    ));
    assert!(live_sender_excluded_from_human_preservation(
        &[],
        human_id,
        UtilityBotUserIdResolution::Unavailable,
        UtilityBotUserIdResolution::Unconfigured,
    ));
    assert!(live_sender_excluded_from_human_preservation(
        &[],
        human_id,
        UtilityBotUserIdResolution::Unconfigured,
        UtilityBotUserIdResolution::Unavailable,
    ));
}

#[test]
fn routine_incident_is_announce_turn_input_and_still_needs_a_required_mention() {
    let announce = 1001;
    let incident = incident_content("quiet", "시간 초과", 4, "");
    assert!(should_admit_turn_message(
        &[],
        Some(announce),
        announce,
        true,
        &incident
    ));
    let notice = prepend_operational_alert_origin("루틴 quiet · 시간 초과 · 3회 연속 실패");
    assert!(!should_admit_turn_message(
        &[],
        Some(announce),
        announce,
        true,
        &notice
    ));
    let channel = ChannelId::new(6551001);
    let mut settings = DiscordBotSettings::default();
    let agent_bot = UserId::new(2002);
    assert!(!should_skip_for_missing_required_mention(
        &settings, channel, false, &incident, agent_bot
    ));
    settings.require_mention_channel_ids.push(channel.get());
    assert!(should_skip_for_missing_required_mention(
        &settings, channel, false, &incident, agent_bot
    ));
}
