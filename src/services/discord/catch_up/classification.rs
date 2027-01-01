use super::restart_notice::is_restart_gap_notice;
use super::status::UtilityBotUserIdResolution;
use crate::services::chat::turn_admission::{
    TurnBotIds, TurnMessageRejection, turn_message_rejection,
};

pub(super) fn catch_up_turn_rejection(
    message: &poise::serenity_prelude::Message,
    current_bot_id: Option<u64>,
    commands: Option<&std::collections::HashSet<String>>,
    allowed_bot_ids: &[u64],
    command: UtilityBotUserIdResolution,
    notify: UtilityBotUserIdResolution,
) -> (Option<TurnMessageRejection>, DeferredHumanRejection) {
    let rejection = turn_message_rejection(
        &crate::services::chat::ids::turn_message(message),
        current_bot_id,
        commands,
        TurnBotIds {
            allowed: allowed_bot_ids,
            command: command.user_id(),
            notify: notify.user_id(),
        },
    );
    match rejection {
        Some(TurnMessageRejection::HumanMention {
            single_target: true,
        }) if notify == UtilityBotUserIdResolution::Unavailable => {
            (None, DeferredHumanRejection::Mention)
        }
        _ => (rejection, DeferredHumanRejection::None),
    }
}

pub(super) fn noticed_messages(
    scanned: &[poise::serenity_prelude::Message],
    bot_user_id: Option<u64>,
) -> std::collections::HashSet<u64> {
    use crate::services::chat::queue::input_owner::ingress::Hold;
    let own = |message: &&poise::serenity_prelude::Message| {
        Some(message.author.id.get()) == bot_user_id
            && Hold::is_notice(super::super::http::message_text(message))
    };
    (scanned.iter().filter(own))
        .filter_map(|notice| notice.message_reference.as_ref())
        .filter(|reference| {
            reference.kind == poise::serenity_prelude::MessageReferenceKind::Default
        })
        .filter_map(|reference| reference.message_id.map(|id| id.get()))
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::chat) enum CatchUpClassification {
    Recover,
    SystemKind,
    SelfAuthored,
    Duplicate,
    TooOld,
    Settled,
    Empty,
    NotAllowed,
}

#[derive(Debug, Default, Clone, Copy)]
pub(in crate::services::chat) struct CatchUpScanStats {
    pub returned: usize,
    pub recovered: usize,
    pub system_kind: usize,
    pub self_authored: usize,
    pub duplicate: usize,
    pub too_old: usize,
    pub settled: usize,
    pub empty: usize,
    pub not_allowed: usize,
}

impl CatchUpScanStats {
    pub(in crate::services::chat) fn record(&mut self, outcome: CatchUpClassification) {
        match outcome {
            CatchUpClassification::Recover => self.recovered += 1,
            CatchUpClassification::SystemKind => self.system_kind += 1,
            CatchUpClassification::SelfAuthored => self.self_authored += 1,
            CatchUpClassification::Duplicate => self.duplicate += 1,
            CatchUpClassification::TooOld => self.too_old += 1,
            CatchUpClassification::Settled => self.settled += 1,
            CatchUpClassification::Empty => self.empty += 1,
            CatchUpClassification::NotAllowed => self.not_allowed += 1,
        }
    }
}

#[derive(Debug, Clone)]
pub(in crate::services::chat) struct CatchUpMessageView {
    pub message_id: u64,
    pub author_id: u64,
    pub author_is_bot: bool,
    pub deferred_human_rejection: DeferredHumanRejection,
    pub age_secs: i64,
    pub trimmed_text: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::services::chat) enum DeferredHumanRejection {
    #[default]
    None,
    Mention,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::chat) enum CatchUpClassificationDecision {
    Determinate(CatchUpClassification),
    UtilityIdentityUnavailable,
}

pub(in crate::services::chat) fn classify_catch_up_message(
    msg: &CatchUpMessageView,
    existing_ids: &std::collections::HashSet<u64>,
    settled_ids: &std::collections::HashSet<u64>,
    max_age_secs: i64,
    allowed_bot_ids: &[u64],
    command_bot_id: Option<u64>,
    notify_bot_id: Option<u64>,
) -> CatchUpClassification {
    if existing_ids.contains(&msg.message_id) {
        return CatchUpClassification::Duplicate;
    }
    if msg.author_is_bot && is_restart_gap_notice(&msg.trimmed_text) {
        return CatchUpClassification::SelfAuthored;
    }
    if msg.trimmed_text.is_empty() {
        return CatchUpClassification::Empty;
    }
    if Some(msg.author_id) == notify_bot_id {
        return CatchUpClassification::NotAllowed;
    }
    if !crate::services::chat::turn_admission::is_allowed_turn_sender(
        allowed_bot_ids,
        command_bot_id,
        msg.author_id,
        msg.author_is_bot,
        &msg.trimmed_text,
    ) {
        return CatchUpClassification::NotAllowed;
    }
    if settled_ids.contains(&msg.message_id) {
        return CatchUpClassification::Settled;
    }
    if msg.age_secs > max_age_secs {
        return CatchUpClassification::TooOld;
    }
    CatchUpClassification::Recover
}

#[allow(clippy::too_many_arguments)]
pub(in crate::services::chat) fn classify_catch_up_message_with_utility_resolution(
    msg: &CatchUpMessageView,
    existing_ids: &std::collections::HashSet<u64>,
    settled_ids: &std::collections::HashSet<u64>,
    max_age_secs: i64,
    allowed_bot_ids: &[u64],
    command_resolution: UtilityBotUserIdResolution,
    notify_resolution: UtilityBotUserIdResolution,
    author_is_authorized: bool,
) -> CatchUpClassificationDecision {
    use CatchUpClassification::{NotAllowed, Recover, TooOld};
    use CatchUpClassificationDecision::{Determinate, UtilityIdentityUnavailable};
    use UtilityBotUserIdResolution::Unavailable;

    let classify = |command, notify| {
        let outcome = classify_catch_up_message(
            msg,
            existing_ids,
            settled_ids,
            max_age_secs,
            allowed_bot_ids,
            command,
            notify,
        );
        let bots = TurnBotIds {
            allowed: allowed_bot_ids,
            command,
            notify,
        };
        if matches!(outcome, Recover | TooOld)
            && !author_is_authorized
            && !bots.is_known_sender(msg.author_id)
        {
            NotAllowed
        } else {
            outcome
        }
    };
    let command = command_resolution.user_id();
    let notify = notify_resolution.user_id();
    let observed = classify(command, notify);
    if msg.deferred_human_rejection == DeferredHumanRejection::Mention
        && matches!(observed, Recover | TooOld)
    {
        return if notify_resolution == Unavailable {
            UtilityIdentityUnavailable
        } else {
            Determinate(NotAllowed)
        };
    }

    if (command_resolution == Unavailable && classify(Some(msg.author_id), notify) != observed)
        || (notify_resolution == Unavailable && classify(command, Some(msg.author_id)) != observed)
    {
        UtilityIdentityUnavailable
    } else {
        Determinate(observed)
    }
}
