use super::health::UtilityBotUserIdResolution;
use super::router::{TurnBotIds, TurnMessageRejection, turn_message_rejection};

pub(super) fn catch_up_turn_rejection(
    message: &poise::serenity_prelude::Message,
    current_bot_id: Option<u64>,
    commands: Option<&std::collections::HashSet<String>>,
    allowed_bot_ids: &[u64],
    announce: UtilityBotUserIdResolution,
    notify: UtilityBotUserIdResolution,
) -> (Option<TurnMessageRejection>, DeferredHumanRejection) {
    let rejection = turn_message_rejection(
        message,
        current_bot_id,
        commands,
        TurnBotIds {
            allowed: allowed_bot_ids,
            announce: announce.user_id(),
            notify: notify.user_id(),
        },
    );
    match rejection {
        Some(TurnMessageRejection::HumanMention {
            single_target: true,
        }) if notify == UtilityBotUserIdResolution::Unavailable => {
            (None, DeferredHumanRejection::Mention)
        }
        // An unresolved announce bot may carry a false Discord bot flag.
        Some(TurnMessageRejection::HumanMention { .. } | TurnMessageRejection::RegisteredSlash)
            if announce == UtilityBotUserIdResolution::Unavailable =>
        {
            (None, DeferredHumanRejection::Sender)
        }
        _ => (rejection, DeferredHumanRejection::None),
    }
}

/// Messages this bot already answered with a queue-hold notice reply in the scanned history,
/// possibly from another node on the same bot account; recovering them owes no second notice.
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

// Both phases ignore historical bot notices; humans quoting the marker can recover.
pub(super) fn is_restart_gap_notice(author_is_bot: bool, text: &str) -> bool {
    author_is_bot && text.starts_with(super::CATCH_UP_TOO_OLD_NOTICE_PREFIX)
}

/// Eligible/rejection buckets for catch-up scans. These are logged separately so
/// "no recovery" is distinguishable from filter, dedupe, and age-window skips.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) enum CatchUpClassification {
    /// Eligible user/allowed-bot message that should be enqueued.
    Recover,
    /// System message kind (thread-created / slash-command etc.) - silently dropped.
    SystemKind,
    /// Authored by this bot (self) - must not re-enqueue our own output.
    SelfAuthored,
    /// Already present in the live mailbox / known set - duplicate.
    Duplicate,
    /// Older than the catch-up max-age window - too late to safely replay.
    TooOld,
    /// Confirmed terminal delivery or an answered text command; prevents replay and DLQ.
    Settled,
    /// Empty content (whitespace only).
    Empty,
    /// Authored by a non-allowed bot or an allowed bot without DISPATCH prefix.
    NotAllowed,
}

/// Per-channel running tally of [`CatchUpClassification`] outcomes - fed into
/// the always-on breakdown log. Keeping this separate from the recovery loop
/// keeps the filter-stats accounting honest and unit-testable.
#[derive(Debug, Default, Clone, Copy)]
pub(in crate::services::discord) struct CatchUpScanStats {
    pub returned: usize,
    pub recovered: usize,
    pub system_kind: usize,
    pub self_authored: usize,
    pub duplicate: usize,
    pub too_old: usize,
    /// #4564: aged messages suppressed by the durable completed-turn ledger.
    /// Tallied separately from `duplicate` so ledger suppression is observable
    /// and never conflated with live-mailbox dedup.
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

/// Plain inputs to the catch-up filter, decoupled from `serenity::Message` so
/// the classification order can be tested without a Discord runtime.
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
    Sender,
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

/// Recovery policy for Discord messages that passed the intake gate. Sender eligibility
/// is decided before the age gate so non-input automation cannot
/// become recovery work or TooOld/DLQ evidence.
pub(in crate::services::discord) fn classify_catch_up_message(
    msg: &CatchUpMessageView,
    existing_ids: &std::collections::HashSet<u64>,
    settled_ids: &std::collections::HashSet<u64>,
    max_age_secs: i64,
    allowed_bot_ids: &[u64],
    announce_bot_id: Option<u64>,
    notify_bot_id: Option<u64>,
) -> CatchUpClassification {
    if existing_ids.contains(&msg.message_id) {
        return CatchUpClassification::Duplicate;
    }
    if is_restart_gap_notice(msg.author_is_bot, &msg.trimmed_text) {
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
        announce_bot_id,
        msg.author_id,
        msg.author_is_bot,
        &msg.trimmed_text,
    ) {
        return CatchUpClassification::NotAllowed;
    }
    // #4564: a confirmed terminal delivery on the durable ledger settles this
    // inbound message. Placed AFTER every sender-eligibility gate
    // (Duplicate/is_restart_gap_notice/Empty/NotAllowed)
    // so ledger consult can never override them (#4443/#4453 invariant), and
    // BEFORE the age gate so an already-answered aged message is Settled rather
    // than TooOld — the #4564 fix. Membership is keyed strictly by `message_id`,
    // so a message NOT on the ledger falls straight through to the age gate.
    if settled_ids.contains(&msg.message_id) {
        return CatchUpClassification::Settled;
    }
    if msg.age_secs > max_age_secs {
        return CatchUpClassification::TooOld;
    }
    CatchUpClassification::Recover
}

pub(super) fn too_old_is_actionable(
    outcome: CatchUpClassification,
    author_id: u64,
    author_is_bot: bool,
    allowed_bot_ids: &[u64],
    announce_bot_id: Option<u64>,
    notify_bot_id: Option<u64>,
) -> bool {
    outcome == CatchUpClassification::TooOld
        && !author_is_bot
        && !allowed_bot_ids.contains(&author_id)
        && announce_bot_id != Some(author_id)
        && notify_bot_id != Some(author_id)
}

#[allow(clippy::too_many_arguments)]
fn disposition_for_utility_ids(
    msg: &CatchUpMessageView,
    existing_ids: &std::collections::HashSet<u64>,
    settled_ids: &std::collections::HashSet<u64>,
    max_age_secs: i64,
    allowed_bot_ids: &[u64],
    announce_bot_id: Option<u64>,
    notify_bot_id: Option<u64>,
    author_is_authorized: bool,
) -> CatchUpDisposition {
    let is_allowed_automation = TurnBotIds {
        allowed: allowed_bot_ids,
        announce: announce_bot_id,
        notify: notify_bot_id,
    }
    .is_known_sender(msg.author_id);
    if msg.deferred_human_rejection == DeferredHumanRejection::Sender && !is_allowed_automation {
        return CatchUpDisposition {
            outcome: CatchUpClassification::NotAllowed,
            actionable_too_old: false,
        };
    }
    let mut outcome = classify_catch_up_message(
        msg,
        existing_ids,
        settled_ids,
        max_age_secs,
        allowed_bot_ids,
        announce_bot_id,
        notify_bot_id,
    );
    // TooOld also persists content to the DLQ, so unauthorized humans are excluded.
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
        actionable_too_old: too_old_is_actionable(
            outcome,
            msg.author_id,
            msg.author_is_bot,
            allowed_bot_ids,
            announce_bot_id,
            notify_bot_id,
        ),
    }
}

fn decision_for_utility_resolution(
    msg: &CatchUpMessageView,
    announce_resolution: UtilityBotUserIdResolution,
    notify_resolution: UtilityBotUserIdResolution,
    disposition_for_ids: impl Fn(Option<u64>, Option<u64>) -> CatchUpDisposition,
) -> CatchUpClassificationDecision {
    let announce_bot_id = announce_resolution.user_id();
    let notify_bot_id = notify_resolution.user_id();
    let observed = disposition_for_ids(announce_bot_id, notify_bot_id);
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

    let announce_alternative =
        matches!(announce_resolution, UtilityBotUserIdResolution::Unavailable)
            .then(|| disposition_for_ids(Some(msg.author_id), notify_bot_id));
    let notify_alternative = matches!(notify_resolution, UtilityBotUserIdResolution::Unavailable)
        .then(|| disposition_for_ids(announce_bot_id, Some(msg.author_id)));

    if announce_alternative.is_some_and(|alternative| alternative != observed)
        || notify_alternative.is_some_and(|alternative| alternative != observed)
    {
        CatchUpClassificationDecision::UtilityIdentityUnavailable
    } else {
        CatchUpClassificationDecision::Determinate(observed.outcome)
    }
}

/// Defer unavailable utility identities only when they change classification or human warnings.
/// This avoids settling unknown automation while letting stable rejections retire.
#[allow(clippy::too_many_arguments)]
pub(in crate::services::discord) fn classify_catch_up_message_with_utility_resolution(
    msg: &CatchUpMessageView,
    existing_ids: &std::collections::HashSet<u64>,
    settled_ids: &std::collections::HashSet<u64>,
    max_age_secs: i64,
    allowed_bot_ids: &[u64],
    announce_resolution: UtilityBotUserIdResolution,
    notify_resolution: UtilityBotUserIdResolution,
    author_is_authorized: bool,
) -> CatchUpClassificationDecision {
    decision_for_utility_resolution(
        msg,
        announce_resolution,
        notify_resolution,
        |announce_bot_id, notify_bot_id| {
            disposition_for_utility_ids(
                msg,
                existing_ids,
                settled_ids,
                max_age_secs,
                allowed_bot_ids,
                announce_bot_id,
                notify_bot_id,
                author_is_authorized,
            )
        },
    )
}
