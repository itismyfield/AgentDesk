use super::*;

pub(in crate::services::discord::router::message_handler) fn claude_tui_busy_followup_refusal_notice(
    reason: Option<crate::services::turn_orchestrator::EnqueueRefusalReason>,
) -> &'static str {
    use crate::services::turn_orchestrator::EnqueueRefusalReason as E;
    match reason {
        Some(
            E::AlreadyActiveTurn
            | E::AbsorbedByActiveTurn
            | E::ClaimedSinceObservation
            | E::SourceIdPendingOrActive,
        ) => CLAUDE_TUI_BUSY_FOLLOWUP_ALREADY_ACTIVE_NOTICE,
        Some(E::SupersededByClear) => "이 입력은 !clear로 폐기했어요.",
        Some(E::SourceIdAlreadyQueued) => CLAUDE_TUI_BUSY_FOLLOWUP_ALREADY_QUEUED_NOTICE,
        Some(E::LastItemDedup) => CLAUDE_TUI_BUSY_FOLLOWUP_DEDUP_NOTICE,
        Some(E::ActorUnreachable | E::MailboxClosed) => {
            CLAUDE_TUI_BUSY_FOLLOWUP_QUEUE_UNREACHABLE_NOTICE
        }
        None => CLAUDE_TUI_BUSY_FOLLOWUP_NOTICE,
    }
}
