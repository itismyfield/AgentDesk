//! #5660 S3: Discord-side pre-admission control routing.
//!
//! Runs before the mailbox turn claim and the inflight record in
//! `intake_turn::handle_text_message`, so an input that completes locally never

use super::super::super::turn_view_reconciler::note_intake_turn_cleared_current as tv_clear_current;
use super::*;
use crate::services::tui_prompt_control::{
    CODEX_LOCAL_CONTROLS, CodexInputClass, classify_codex_input,
};

/// Where one pre-admission input goes. Pure classification, no I/O.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PreAdmissionRoute {
    Continue,
    LocalControl { name: String, args: String },
    RejectControl { raw_name: String },
}

/// What [`resolve`] did with the input, as seen by the caller.
pub(super) enum PreAdmission {
    HandledLocally,
    Continue,
}

/// The routing table; the first matching branch wins and the order is the
/// contract. `has_preloaded_uploads` describes the local `pending_uploads`
/// vector at the gate, which after `[R1]` holds exactly the uploads this
/// invocation was handed, plus session uploads for ordinary inputs. Locally
/// completable inputs leave session state untouched until classification passes.
pub(super) fn route(
    provider: &ProviderKind,
    dispatch_reset: (bool, bool),
    has_preloaded_uploads: bool,
    user_text: &str,
) -> PreAdmissionRoute {
    // 1. A reset/recreate dispatch is never classified as a control.
    if dispatch_reset.0 || dispatch_reset.1 {
        return PreAdmissionRoute::Continue;
    }
    if has_preloaded_uploads {
        return PreAdmissionRoute::Continue;
    }
    // 5/6. Codex control registry, shared verbatim with the wrapper; else continue.
    if !matches!(provider, ProviderKind::Codex) {
        return PreAdmissionRoute::Continue;
    }
    match classify_codex_input(user_text) {
        CodexInputClass::LocalControl { name, args } => {
            PreAdmissionRoute::LocalControl { name, args }
        }
        CodexInputClass::UnsupportedControl { raw_name } => {
            PreAdmissionRoute::RejectControl { raw_name }
        }
        CodexInputClass::ProviderPrompt => PreAdmissionRoute::Continue,
    }
}

/// Sound over-approximation of "this text can finish without a provider turn".
pub(super) fn may_complete_locally(user_text: &str) -> bool {
    matches!(
        classify_codex_input(user_text),
        CodexInputClass::LocalControl { .. } | CodexInputClass::UnsupportedControl { .. }
    )
}

/// `[R1]/[R2]`: takes ordinary input state early; locally completable input
/// state is deferred until classification passes, so a locally completed input
/// consumes nothing. Must be called with
/// the ORIGINAL channel id, never a dispatch thread it was redirected to.
pub(super) async fn take_channel_input_state(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
) -> (
    crate::services::cluster::attachment_transfer::uploads::PendingUploads,
    bool,
) {
    let mut data = shared.core.lock().await;
    data.sessions
        .get_mut(&channel_id)
        .map(|s| {
            let was_cleared = s.cleared;
            s.cleared = false;
            (std::mem::take(&mut s.pending_uploads), was_cleared)
        })
        .unwrap_or_default()
}

/// Reason code and Discord text for a control that produced no provider turn.
/// `/model` reports and changes nothing, matching the wrapper (#5660); a
/// command-shaped token outside the registry is refused by its raw spelling.
fn codex_control_notice(routed: &PreAdmissionRoute) -> Option<(&'static str, String)> {
    match routed {
        PreAdmissionRoute::LocalControl { name, args } => {
            let mut notice = format!(
                "`{name}` 은 로컬에서 끝나는 Codex 컨트롤이라 provider 턴을 만들지 않았습니다."
            );
            if !args.is_empty() {
                notice.push_str(&format!(
                    "\n모델 변경은 지원하지 않습니다(읽기 전용). 요청한 값 `{args}` 은 적용되지 않았습니다."
                ));
            }
            Some(("codex_local_control", notice))
        }
        PreAdmissionRoute::RejectControl { raw_name } => Some((
            "codex_unsupported_control",
            format!(
                "지원하지 않는 명령입니다: `{raw_name}`\n지원 명령: {}\n경로를 보내려던 것이라면 하위 경로를 붙이거나(`/data/x`) 문장 앞에 단어를 두세요.",
                CODEX_LOCAL_CONTROLS.join(", ")
            ),
        )),
        _ => None,
    }
}

async fn send_pre_admission_notice(
    http: &Arc<serenity::http::Http>,
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    reason_code: &'static str,
    notice: &str,
) {
    let notice = crate::services::discord::session_notice::subtext("ℹ️", notice);
    rate_limit_wait(shared, channel_id).await;
    if let Err(error) = channel_id.say(http, &notice).await {
        tracing::warn!(
            channel_id = channel_id.get(),
            reason_code,
            "failed to send Codex pre-admission control notice: {error}"
        );
        let target = format!("channel:{}", channel_id.get());
        let session_key =
            build_adk_session_key(shared, channel_id, &ProviderKind::Codex, None).await;
        crate::services::message_outbox::enqueue_lifecycle_notification_best_effort_async(
            shared.pg_pool.as_ref(),
            &target,
            session_key.as_deref(),
            reason_code,
            &notice,
        )
        .await;
    }
}

/// A locally handled input that came in as the owner's claimed front leaves the queue before the
/// caller returns; dropping that claim unsettled would hold every later front behind it.
pub(super) async fn handled_locally(owner: Option<OwnerTurn>) -> Result<IntakeExecution, Error> {
    if let Some(owner) = owner {
        owner.complete_locally().await;
    }
    Ok(IntakeExecution::Executed)
}

/// Executes [`route`]'s decision; `HandledLocally` means the caller returns.
pub(super) async fn resolve(
    runtime: (
        &Arc<serenity::http::Http>,
        &Arc<SharedData>,
        &ProviderKind,
        bool,
    ),
    channels: (ChannelId, MessageId),
    input: (&str, Option<&str>),
    dispatch_reset: (bool, bool),
) -> PreAdmission {
    let (http, shared, provider, has_preloaded_uploads) = runtime;
    let (channel_id, user_msg_id) = channels;
    let (user_text, dispatch_id_for_thread) = input;
    match route(provider, dispatch_reset, has_preloaded_uploads, user_text) {
        PreAdmissionRoute::Continue => PreAdmission::Continue,
        control => {
            if should_add_turn_pending_reaction(dispatch_id_for_thread)
                && !super::super::super::is_internal_message_id(user_msg_id)
            {
                tv_clear_current(
                    shared,
                    http,
                    channel_id,
                    user_msg_id,
                    "intake_local_control",
                )
                .await;
            }
            if let Some((reason, notice)) = codex_control_notice(&control) {
                send_pre_admission_notice(http, shared, channel_id, reason, &notice).await;
            }
            PreAdmission::HandledLocally
        }
    }
}

#[cfg(test)]
pub(super) mod pre_admission_control_tests {
    use super::*;

    const NO_RESET: (bool, bool) = (false, false);

    fn cont() -> PreAdmissionRoute {
        PreAdmissionRoute::Continue
    }

    fn codex(text: &str) -> PreAdmissionRoute {
        route(&ProviderKind::Codex, NO_RESET, false, text)
    }

    #[test]
    fn route_branch_table_is_pinned() {
        let model = |args: &str| PreAdmissionRoute::LocalControl {
            name: "/model".to_string(),
            args: args.to_string(),
        };
        let reject = |raw: &str| PreAdmissionRoute::RejectControl {
            raw_name: raw.to_string(),
        };
        let carried = |text: &str| route(&ProviderKind::Codex, NO_RESET, true, text);
        assert_eq!(codex("/model"), model(""));
        assert_eq!(codex("/model gpt-5.6-codex"), model("gpt-5.6-codex"));
        assert_eq!(codex("/tmp 용량을 설명해줘"), cont());
        assert_eq!(codex("/model\n실제 요청"), cont());
        assert_eq!(codex("/frobnicate"), reject("/frobnicate"));
        assert_eq!(codex("/goal clear"), reject("/goal"));
        assert_eq!(carried("/model"), cont());
        assert_eq!(carried("/frobnicate"), cont());
    }

    pub(crate) fn session_with(uploads: &[&str], cleared: bool) -> DiscordSession {
        DiscordSession {
            session_id: None,
            memento_context_loaded: false,
            memento_reflected: false,
            current_path: None,
            history: Vec::new(),
            pending_uploads: uploads.iter().map(|u| (*u).into()).collect(),
            cleared,
            channel_id: None,
            channel_name: None,
            category_name: None,
            last_active: tokio::time::Instant::now(),
            worktree: None,
            born_generation: 0,
        }
    }

    pub(crate) async fn fixture(session: Option<DiscordSession>) -> (Arc<SharedData>, ChannelId) {
        let shared = crate::services::discord::make_shared_data_for_tests();
        let channel = ChannelId::new(5_660_003);
        if let Some(session) = session {
            shared.core.lock().await.sessions.insert(channel, session);
        }
        (shared, channel)
    }
}
