use super::health::UtilityBotUserIdResolution;
use super::restart_notice::is_restart_gap_notice;
use super::router::{TurnBotIds, TurnMessageRejection, turn_message_rejection};

pub(super) fn catch_up_turn_rejection(
    message: &poise::serenity_prelude::Message,
    current_bot_id: Option<u64>,
    commands: Option<&std::collections::HashSet<String>>,
    allowed_bot_ids: &[u64],
    command: UtilityBotUserIdResolution,
    notify: UtilityBotUserIdResolution,
) -> (Option<TurnMessageRejection>, DeferredHumanRejection) {
    let rejection = turn_message_rejection(
        message,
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
    use crate::services::discord::queue_io::input_owner::ingress::Hold;
    let own = |message: &&poise::serenity_prelude::Message| {
        Some(message.author.id.get()) == bot_user_id && Hold::is_notice(&message.content)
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
pub(in crate::services::discord) enum CatchUpClassification {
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
pub(in crate::services::discord) struct CatchUpScanStats {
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
    pub(in crate::services::discord) fn record(&mut self, outcome: CatchUpClassification) {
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
pub(in crate::services::discord) struct CatchUpMessageView {
    pub message_id: u64,
    pub author_id: u64,
    pub author_is_bot: bool,
    pub deferred_human_rejection: DeferredHumanRejection,
    pub age_secs: i64,
    pub trimmed_text: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::services::discord) enum DeferredHumanRejection {
    #[default]
    None,
    Mention,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) enum CatchUpClassificationDecision {
    Determinate(CatchUpClassification),
    UtilityIdentityUnavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CatchUpDisposition {
    outcome: CatchUpClassification,
    actionable_too_old: bool,
}

pub(in crate::services::discord) fn classify_catch_up_message(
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
    if is_restart_gap_notice(&msg.trimmed_text) {
        return CatchUpClassification::SelfAuthored;
    }
    if msg.trimmed_text.is_empty() {
        return CatchUpClassification::Empty;
    }
    if Some(msg.author_id) == notify_bot_id {
        return CatchUpClassification::NotAllowed;
    }
    if !super::is_allowed_turn_sender(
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
fn disposition_for_utility_ids(
    msg: &CatchUpMessageView,
    existing_ids: &std::collections::HashSet<u64>,
    settled_ids: &std::collections::HashSet<u64>,
    max_age_secs: i64,
    allowed_bot_ids: &[u64],
    command_bot_id: Option<u64>,
    notify_bot_id: Option<u64>,
    author_is_authorized: bool,
) -> CatchUpDisposition {
    let is_allowed_automation = TurnBotIds {
        allowed: allowed_bot_ids,
        command: command_bot_id,
        notify: notify_bot_id,
    }
    .is_known_sender(msg.author_id);
    let mut outcome = classify_catch_up_message(
        msg,
        existing_ids,
        settled_ids,
        max_age_secs,
        allowed_bot_ids,
        command_bot_id,
        notify_bot_id,
    );
    if matches!(
        outcome,
        CatchUpClassification::Recover | CatchUpClassification::TooOld
    ) && !is_allowed_automation
        && !author_is_authorized
    {
        outcome = CatchUpClassification::NotAllowed;
    }
    CatchUpDisposition {
        outcome,
        actionable_too_old: outcome == CatchUpClassification::TooOld,
    }
}

fn decision_for_utility_resolution(
    msg: &CatchUpMessageView,
    command_resolution: UtilityBotUserIdResolution,
    notify_resolution: UtilityBotUserIdResolution,
    disposition_for_ids: impl Fn(Option<u64>, Option<u64>) -> CatchUpDisposition,
) -> CatchUpClassificationDecision {
    let command_bot_id = command_resolution.user_id();
    let notify_bot_id = notify_resolution.user_id();
    let observed = disposition_for_ids(command_bot_id, notify_bot_id);
    if msg.deferred_human_rejection == DeferredHumanRejection::Mention
        && matches!(
            observed.outcome,
            CatchUpClassification::Recover | CatchUpClassification::TooOld
        )
    {
        return if notify_resolution == UtilityBotUserIdResolution::Unavailable {
            CatchUpClassificationDecision::UtilityIdentityUnavailable
        } else {
            CatchUpClassificationDecision::Determinate(CatchUpClassification::NotAllowed)
        };
    }

    let command_alternative = matches!(command_resolution, UtilityBotUserIdResolution::Unavailable)
        .then(|| disposition_for_ids(Some(msg.author_id), notify_bot_id));
    let notify_alternative = matches!(notify_resolution, UtilityBotUserIdResolution::Unavailable)
        .then(|| disposition_for_ids(command_bot_id, Some(msg.author_id)));

    if command_alternative.is_some_and(|alternative| alternative != observed)
        || notify_alternative.is_some_and(|alternative| alternative != observed)
    {
        CatchUpClassificationDecision::UtilityIdentityUnavailable
    } else {
        CatchUpClassificationDecision::Determinate(observed.outcome)
    }
}

#[allow(clippy::too_many_arguments)]
pub(in crate::services::discord) fn classify_catch_up_message_with_utility_resolution(
    msg: &CatchUpMessageView,
    existing_ids: &std::collections::HashSet<u64>,
    settled_ids: &std::collections::HashSet<u64>,
    max_age_secs: i64,
    allowed_bot_ids: &[u64],
    command_resolution: UtilityBotUserIdResolution,
    notify_resolution: UtilityBotUserIdResolution,
    author_is_authorized: bool,
) -> CatchUpClassificationDecision {
    decision_for_utility_resolution(
        msg,
        command_resolution,
        notify_resolution,
        |command_bot_id, notify_bot_id| {
            disposition_for_utility_ids(
                msg,
                existing_ids,
                settled_ids,
                max_age_secs,
                allowed_bot_ids,
                command_bot_id,
                notify_bot_id,
                author_is_authorized,
            )
        },
    )
}
