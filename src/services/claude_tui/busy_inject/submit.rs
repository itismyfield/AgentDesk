//! Entry policies share the same composer lock, safety checks and submission transaction.
use super::*;

pub fn inject_report(pane: &BusyTarget, request: &Request<'_>, timing: &Timing) -> Report {
    inject_gated_with(pane, request, timing, Policy::BUSY_ONLY)
}

// The caller limits this policy to Claude tmux channels with confirmed transcript output.
pub fn inject_report_any_turn(pane: &BusyTarget, request: &Request<'_>, timing: &Timing) -> Report {
    let policy = Policy {
        gate: TurnGate::AnyTurn,
        answer: Answer::Declared,
        screen_proven: false,
    };
    inject_gated_with(pane, request, timing, policy)
}

#[cfg(unix)]
pub fn inject_owned(
    pane: &BusyTarget,
    request: &Request<'_>,
    timing: &Timing,
    declared: bool,
) -> Report {
    let policy = Policy {
        gate: TurnGate::AnyTurn,
        answer: match declared {
            true => Answer::Declared,
            false => Answer::FromRow,
        },
        screen_proven: true,
    };
    inject_gated_with(pane, request, timing, policy)
}

pub(super) fn inject_gated_with(
    pane: &BusyTarget,
    request: &Request<'_>,
    timing: &Timing,
    policy: Policy,
) -> Report {
    use crate::services::tui_input::busy_inject::{tmux_names, validate_and_lock};
    let text = frame(
        request.source,
        request.author,
        request.name,
        request.nonce,
        request.text,
    );
    let text = text.as_str();
    validate_and_lock(
        text,
        (request.nonce, request.text),
        timing,
        tmux_names(request.session, request.nonce),
        Report::not_sent(Veto::InvalidInput),
        Report::not_sent(Veto::LockContended),
        || {
            super::super::composer_lock::try_with_composer_mutation_lock(request.session, || {
                use crate::services::tui_prompt_dedupe as dedupe;
                let own = matches!(policy.answer, Answer::Declared);
                // The hook may observe the frame before its submission receipt returns.
                let reader = |reads| {
                    let declare = crate::services::tui_input::human_frame::history::declare_reader;
                    declare("claude", request.session, request.nonce, reads);
                };
                if own {
                    reader(true);
                    dedupe::record_discord_originated_prompt("claude", request.session, text);
                }
                let report = inject_locked(pane, request, text, timing, policy);
                if own && matches!(&report.outcome, Outcome::NotSent(_)) {
                    reader(false);
                    dedupe::remove_discord_originated_prompt("claude", request.session, text);
                }
                report
            })
        },
    )
}
