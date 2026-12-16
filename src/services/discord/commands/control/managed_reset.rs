use super::*;
use crate::services::session_host::{self, TmuxSourceAuthority};

pub(super) const VERIFIED_CODEX_RESET_REFUSAL: &str =
    "검증된 Codex 실행은 출력 처리가 확정될 때까지 초기화할 수 없어요. 세션과 대기열을 유지했어요";

pub(in crate::services::discord) async fn verified_codex_reset_refusal(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
) -> Option<&'static str> {
    verified_codex_reset_refusal_for_target(shared, provider, channel_id, None).await
}

pub(in crate::services::discord) async fn verified_codex_reset_refusal_for_target(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
    approved_tmux: Option<&str>,
) -> Option<&'static str> {
    #[cfg(unix)]
    if matches!(provider, ProviderKind::Codex) {
        let tmux = {
            let data = shared.core.lock().await;
            data.sessions
                .get(&channel_id)
                .and_then(|session| session.channel_name.as_deref())
                .map(|name| provider.build_tmux_session_name(name))
        };
        let tmux = approved_tmux.or(tmux.as_deref());
        let canary = crate::services::codex_tui::canary::CANARY_TMUX;
        let canary_channel = crate::services::codex_tui::canary::CANARY_CHANNEL;
        // Hold the exact trial target before its in-progress launch can publish a pin.
        if channel_id.get() == canary_channel
            && crate::services::codex_tui::canary::enabled_for(canary)
            && (tmux == Some(canary)
                || (tmux.is_none()
                    && crate::services::discord::tui_prompt_relay::resolve_known_tmux_channel_id(
                        shared, canary,
                    ) == Some(canary_channel)))
        {
            return Some(VERIFIED_CODEX_RESET_REFUSAL);
        }
        // A lost session row cannot erase the incarnation's pinned source evidence.
        if tmux.is_some_and(crate::services::tui_prompt_dedupe::codex_verified_requires_proof)
            || crate::services::tui_prompt_dedupe::codex_verified_channel_requires_proof(
                channel_id.get(),
            )
        {
            return Some(VERIFIED_CODEX_RESET_REFUSAL);
        }
    }
    #[cfg(not(unix))]
    let _ = (shared, provider, channel_id, approved_tmux);
    None
}

pub(in crate::services::discord) fn reset_managed_process_session(session_name: &str) -> bool {
    #[cfg(unix)]
    if crate::services::tui_prompt_dedupe::codex_verified_requires_proof(session_name) {
        return false;
    }
    let ended = end_managed_process_session(session_name);
    ended.reset && !ended.tmux_unconfirmed
}

/// What ending a managed session did: whether anything ended, and whether a tmux session that
/// existed, or could not be ruled out, was not confirmed killed.
pub(super) struct ManagedEnd {
    pub(super) reset: bool,
    pub(super) tmux_unconfirmed: bool,
}

/// Kills the session's process tree and tmux session and removes its launch files; a verified
/// Codex incarnation's spawn nonce goes with them, so its pin does not hold the next launch.
pub(super) fn end_managed_process_session(session_name: &str) -> ManagedEnd {
    #[cfg(unix)]
    let Ok(fence) =
        crate::services::tmux_common::runtime_hint_fence::RuntimeHintFence::acquire(session_name)
    else {
        return ManagedEnd {
            reset: false,
            tmux_unconfirmed: true,
        };
    };
    end_process(
        session_name,
        None,
        #[cfg(unix)]
        &fence,
    )
}

pub(super) fn end_under_source(
    authority: &TmuxSourceAuthority<'_>,
    #[cfg(unix)] fence: &crate::services::tmux_common::runtime_hint_fence::RuntimeHintFence,
) -> ManagedEnd {
    end_process(
        authority.session(),
        Some(authority),
        #[cfg(unix)]
        fence,
    )
}

fn end_process(
    session_name: &str,
    authority: Option<&TmuxSourceAuthority<'_>>,
    #[cfg(unix)] fence: &crate::services::tmux_common::runtime_hint_fence::RuntimeHintFence,
) -> ManagedEnd {
    #[cfg(unix)]
    if fence.validate(session_name).is_err() {
        return ManagedEnd {
            reset: false,
            tmux_unconfirmed: true,
        };
    }
    #[cfg(not(unix))]
    let _ = authority;
    let mut reset = false;
    let lingering_pid =
        crate::services::session_backend::process_session_pid(session_name).map(|pid| pid as i32);
    if let Some(handle) = crate::services::session_backend::remove_process_session(session_name) {
        crate::services::session_backend::terminate_process_handle(handle);
        reset = true;
    } else if let Some(pid) = lingering_pid {
        if let Ok(pid) = u32::try_from(pid) {
            crate::services::process::kill_pid_tree(pid);
            reset = true;
        }
    }

    #[cfg(unix)]
    let tmux_unconfirmed = {
        use crate::services::{platform::tmux, session_host::SessionPresence};
        match tmux::session_presence(session_name) {
            SessionPresence::Missing => false,
            // A failed probe may hide a live session: kill it too, confirmed only if the kill lands.
            SessionPresence::Present | SessionPresence::ProbeFailed => {
                crate::services::tmux_diagnostics::record_tmux_exit_reason(
                    session_name,
                    "managed session reset",
                );
                let killed = session_host::TmuxHost.kill(session_name, "managed session reset");
                if killed {
                    let cleaned = if let Some(authority) = authority {
                        crate::services::tmux_common::cleanup_session_temp_files_under_source_authority(authority,session_name,fence)
                    } else {
                        crate::services::tmux_common::cleanup_session_temp_files_under_fence(
                            fence,
                            session_name,
                        )
                    };
                    if cleaned.is_err() {
                        return ManagedEnd {
                            reset: true,
                            tmux_unconfirmed: true,
                        };
                    }
                    reset = true;
                }
                !killed
            }
        }
    };
    #[cfg(not(unix))]
    let tmux_unconfirmed = false;

    ManagedEnd {
        reset,
        tmux_unconfirmed,
    }
}
