pub(in crate::services::discord) const BOUND_TRANSCRIPT_FROZEN_ALERT_SECS: u64 = 5 * 60;

const ALERT_REASON_FRESH: std::time::Duration = std::time::Duration::from_secs(120);

mod o_witness;
mod transition_log;

pub(in crate::services::discord) use o_witness::{OWitness, classify_relay_stall, o_owns};
pub(in crate::services::discord) use transition_log::{Transition, TransitionLog};

#[cfg(not(test))]
static STALL_LOG: std::sync::LazyLock<TransitionLog> =
    std::sync::LazyLock::new(TransitionLog::default);
#[cfg(test)]
thread_local! {
    static STALL_LOG: TransitionLog = TransitionLog::default();
}

fn with_stall_log<R>(read: impl FnOnce(&TransitionLog) -> R) -> R {
    #[cfg(not(test))]
    return read(&STALL_LOG);
    #[cfg(test)]
    STALL_LOG.with(read)
}

pub(in crate::services::discord) fn health_reasons() -> Vec<String> {
    with_stall_log(|log| log.reasons(ALERT_REASON_FRESH, tokio::time::Instant::now()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(in crate::services::discord) struct TranscriptBindingStallView {
    pub relay_attached: bool,
    pub tmux_alive: bool,
    pub bound_transcript_idle_secs: Option<u64>,
    pub turn_open: bool,
    pub rotation_pending: bool,
    pub binding_session_is_superseded: bool,
    pub turn_age_secs: Option<u64>,
    pub o: Option<OWitness>,
}

enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(in crate::services::discord) enum TranscriptBindingStall {
        None => "none",
        FrozenAfterSessionRotation => "frozen_after_session_rotation",
        FrozenWithLiveTurn => "frozen_with_live_turn",
        ODeliveryStalled => "o_delivery_stalled",
        ODrainedTurnOpen => "o_drained_turn_open",
        OUnwitnessed => "o_unwitnessed",
    }
    pub(in crate::services::discord) const fn as_str(self) -> &'static str
);

impl TranscriptBindingStall {
    const fn describe(self) -> &'static str {
        match self {
            Self::None => "delivery binding stall cleared",
            Self::FrozenAfterSessionRotation | Self::FrozenWithLiveTurn => {
                "#5188: delivery binding points at a transcript that stopped growing while the \
                 pane is alive and output is owed; relay frame counters cannot show this because \
                 nothing is ever attempted against a file that does not grow"
            }
            Self::ODeliveryStalled => {
                "O owes this channel pieces but its ledger has not moved for minutes while the turn is open"
            }
            Self::ODrainedTurnOpen => {
                "O delivered this turn and the native turn ended, but the mailbox still holds it open"
            }
            Self::OUnwitnessed => {
                "O owns this channel's body but no running writer reports its position for an open turn"
            }
        }
    }

    pub(in crate::services::discord) const fn is_alerting(self) -> bool {
        !matches!(self, Self::None)
    }
}

pub(in crate::services::discord) fn classify_transcript_binding_stall(
    view: TranscriptBindingStallView,
) -> TranscriptBindingStall {
    if !view.tmux_alive {
        return TranscriptBindingStall::None;
    }
    if let Some(o) = view.o {
        return classify_o_turn(
            o,
            view.turn_open,
            view.turn_age_secs,
            view.bound_transcript_idle_secs,
        );
    }
    if !view.relay_attached {
        return TranscriptBindingStall::None;
    }
    let Some(idle_secs) = view.bound_transcript_idle_secs else {
        return TranscriptBindingStall::None;
    };
    let idle_secs = view
        .turn_age_secs
        .map_or(idle_secs, |age| idle_secs.min(age));
    if idle_secs < BOUND_TRANSCRIPT_FROZEN_ALERT_SECS {
        return TranscriptBindingStall::None;
    }
    if view.rotation_pending || view.binding_session_is_superseded {
        return TranscriptBindingStall::FrozenAfterSessionRotation;
    }
    if view.turn_open {
        return TranscriptBindingStall::FrozenWithLiveTurn;
    }
    TranscriptBindingStall::None
}

fn classify_o_turn(
    witness: OWitness,
    turn_open: bool,
    turn_age_secs: Option<u64>,
    transcript_idle_secs: Option<u64>,
) -> TranscriptBindingStall {
    let threshold = BOUND_TRANSCRIPT_FROZEN_ALERT_SECS;
    if !turn_open || turn_age_secs.is_none_or(|age| age < threshold) {
        return TranscriptBindingStall::None;
    }
    let turn_age = turn_age_secs.unwrap_or_default();
    match witness {
        OWitness::Unwitnessed => TranscriptBindingStall::OUnwitnessed,
        OWitness::Seen { still_secs, .. } if still_secs < threshold => TranscriptBindingStall::None,
        OWitness::Seen { debt: 1.., .. } => TranscriptBindingStall::ODeliveryStalled,
        OWitness::Seen { unsealed: true, .. } => TranscriptBindingStall::None,
        OWitness::Seen { still_secs, .. }
            if still_secs < turn_age
                && transcript_idle_secs.is_some_and(|idle| idle >= threshold) =>
        {
            TranscriptBindingStall::ODrainedTurnOpen
        }
        OWitness::Seen { .. } => TranscriptBindingStall::None,
    }
}

#[cfg(all(test, unix))]
pub(crate) fn o_verdict_for_tests(channel: u64, turn_age_secs: u64) -> &'static str {
    let position = crate::services::tui_o::writer::progress::read(channel);
    let witness = o_witness::witness_for_tests(channel, position, tokio::time::Instant::now());
    classify_o_turn(witness, true, Some(turn_age_secs), Some(u64::MAX)).as_str()
}

pub(in crate::services::discord) fn resolve_bound_selector(
    watcher_output_path: Option<&str>,
    binding: Option<&crate::services::tui_prompt_dedupe::TuiRuntimeBinding>,
) -> (Option<String>, Option<String>) {
    fn non_blank(value: Option<&str>) -> Option<String> {
        value
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    }

    let bound_output_path = non_blank(watcher_output_path)
        .or_else(|| non_blank(binding.map(|binding| binding.relay_output_path())));
    let bound_session_id = non_blank(binding.and_then(|binding| binding.session_id.as_deref()));
    (bound_output_path, bound_session_id)
}

#[derive(Clone, Copy, Debug, Default)]
pub(in crate::services::discord) struct TurnFacts {
    pub channel_id: u64,
    pub relay_attached: bool,
    pub turn_open: bool,
    pub turn_age_secs: Option<u64>,
}

impl TurnFacts {
    pub(in crate::services::discord) fn new(
        channel_id: u64,
        mailbox: &crate::services::turn_orchestrator::ChannelMailboxSnapshot,
        session: &super::session_enrichment::SessionEnrichment,
    ) -> Self {
        Self {
            channel_id,
            relay_attached: session.attached,
            turn_open: mailbox.cancel_token.is_some() || mailbox.active_user_message_id.is_some(),
            turn_age_secs: turn_age_secs(mailbox),
        }
    }
}

pub(in crate::services::discord) fn turn_age_secs(
    mailbox: &crate::services::turn_orchestrator::ChannelMailboxSnapshot,
) -> Option<u64> {
    let started = mailbox.turn_started_at?.timestamp();
    Some(
        chrono::Utc::now()
            .timestamp()
            .saturating_sub(started)
            .max(0) as u64,
    )
}

pub(in crate::services::discord) fn resolve_transcript_binding_stall(
    provider_name: &str,
    tmux_session: Option<&str>,
    bound_output_path: Option<&str>,
    bound_session_id: Option<&str>,
    is_e2e_cell: fn(u64) -> bool,
    tmux_session_alive: Option<bool>,
    turn: TurnFacts,
) -> TranscriptBindingStall {
    let bound_transcript_idle_secs = bound_output_path
        .map(std::path::Path::new)
        .and_then(|path| std::fs::metadata(path).ok())
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|modified| modified.elapsed().ok())
        .map(|elapsed| elapsed.as_secs());
    let hook_adopted_session_id =
        tmux_session.and_then(crate::services::tui_prompt_dedupe::hook_adopted_claude_session_id);
    let binding_session_is_superseded = match (
        bound_session_id.map(str::trim),
        hook_adopted_session_id.as_deref(),
    ) {
        (Some(bound), Some(adopted)) if !bound.is_empty() => bound != adopted,
        _ => false,
    };
    let o = o_witness::observe(turn.channel_id);
    let stall = classify_transcript_binding_stall(TranscriptBindingStallView {
        relay_attached: turn.relay_attached,
        tmux_alive: tmux_session_alive == Some(true),
        bound_transcript_idle_secs,
        turn_open: turn.turn_open,
        rotation_pending: tmux_session.is_some_and(|tmux| {
            crate::services::tui_prompt_dedupe::claude_session_rotation_for_tmux(tmux).is_some()
        }),
        binding_session_is_superseded,
        turn_age_secs: turn.turn_age_secs,
        o,
    });
    let key = format!(
        "{provider_name}\u{1f}{}\u{1f}{}\u{1f}{}",
        turn.channel_id,
        tmux_session.unwrap_or(""),
        bound_output_path.unwrap_or("")
    );
    let state = stall.is_alerting().then(|| {
        let reason = o.map(|_| {
            format!(
                "o_stall:{}:{provider_name}:{}",
                stall.as_str(),
                turn.channel_id
            )
        });
        (stall.as_str(), reason)
    });
    let transition = with_stall_log(|log| log.record(&key, state, tokio::time::Instant::now()));
    if transition.warns() {
        let previous = match transition {
            Transition::Changed(previous) => previous,
            _ => "none",
        };
        if is_e2e_cell(turn.channel_id) {
            tracing::debug!(
                provider = provider_name,
                channel_id = turn.channel_id,
                previous,
                transcript_binding_stall = stall.as_str(),
                "{}",
                stall.describe()
            );
            return stall;
        }
        tracing::warn!(
            provider = provider_name,
            channel_id = turn.channel_id,
            tmux_session = tmux_session.unwrap_or(""),
            bound_output_path = bound_output_path.unwrap_or(""),
            bound_session_id = bound_session_id.unwrap_or(""),
            hook_adopted_session_id = hook_adopted_session_id.as_deref().unwrap_or(""),
            binding_session_is_superseded,
            bound_transcript_idle_secs = bound_transcript_idle_secs.unwrap_or(0),
            turn_age_secs = turn.turn_age_secs.unwrap_or(0),
            o_witness = ?o,
            previous,
            transcript_binding_stall = stall.as_str(),
            "{}",
            stall.describe()
        );
    } else if let Transition::Ended(previous) = transition {
        tracing::info!(
            provider = provider_name,
            channel_id = turn.channel_id,
            tmux_session = tmux_session.unwrap_or(""),
            previous,
            "delivery binding stall cleared"
        );
    }
    stall
}

#[cfg(test)]
mod o_verdict_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn frozen() -> TranscriptBindingStallView {
        TranscriptBindingStallView {
            relay_attached: true,
            tmux_alive: true,
            bound_transcript_idle_secs: Some(BOUND_TRANSCRIPT_FROZEN_ALERT_SECS),
            turn_open: false,
            rotation_pending: false,
            binding_session_is_superseded: false,
            turn_age_secs: None,
            o: None,
        }
    }

    #[test]
    fn a_binding_left_on_a_superseded_session_alerts_after_the_rotation_record_is_gone() {
        let residual = TranscriptBindingStallView {
            rotation_pending: false,
            turn_open: false,
            binding_session_is_superseded: true,
            ..frozen()
        };
        assert_eq!(
            classify_transcript_binding_stall(residual),
            TranscriptBindingStall::FrozenAfterSessionRotation,
            "rotation record retired + no inflight + binding still on the frozen \
             transcript is the residual #5188 shape; returning None here is what \
             let it stay silent for 31 minutes"
        );
        assert!(classify_transcript_binding_stall(residual).is_alerting());
    }
}
