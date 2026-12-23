//! The replay check of an intake turn, right before its inflight projection is saved.

use super::*;
use crate::db::replay_disposition::write::CanonicalInput;
use crate::services::discord::replay_policy;
use crate::services::discord::replay_policy::permit::EffectTarget;
use crate::services::discord::router::intake_dispatch::replay_admission::{
    self as admission, PreparedEffectProjection, ReplayStart, StartStop,
};
#[cfg(unix)]
use crate::services::tui_o::writer::agy_delivery::SettledInput;

pub(in crate::services::discord::router::message_handler) mod common;

/// What the turn's start registers besides the inflight request itself.
pub(super) struct StartRequest<'a> {
    pub(super) provider: &'a ProviderKind,
    pub(super) channel_id: ChannelId,
    pub(super) agent_id: Option<&'a str>,
    pub(super) reply_context: Option<&'a str>,
    pub(super) uploads: &'a crate::services::cluster::attachment_transfer::uploads::PendingUploads,
    pub(super) session_key: Option<&'a str>,
    pub(super) prompt: &'a str,
}

/// A start and whether it is fresh, or the turn's result once a refused start is settled.
type Checked = Result<(ReplayStart, bool), Result<IntakeExecution, Error>>;

/// Runs `admit`, settling a refused start with `stop`; boxed inside this plain function so the
/// check's store futures never sit in the intake turn's poll frame.
pub(super) fn check<'a>(
    shared: &'a Arc<SharedData>,
    request: StartRequest<'a>,
    inflight: &'a mut InflightTurnState,
    cancel_token: &'a Arc<CancelToken>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Checked> + Send + 'a>> {
    Box::pin(async move {
        let provider = request.provider;
        match admit(shared, request, inflight).await {
            Ok(started) => Ok(started),
            Err(refused) => Err(stop(shared, provider, inflight, cancel_token, refused).await),
        }
    })
}

async fn admit(
    shared: &Arc<SharedData>,
    request: StartRequest<'_>,
    inflight: &mut InflightTurnState,
) -> Result<(ReplayStart, bool), StartStop> {
    let channel = request.channel_id.get().to_string();
    let continuation = replay_policy::take_continuation();
    let uploads: Vec<String> = request
        .uploads
        .iter()
        .map(|upload| upload.history_record())
        .collect();
    let sources = inflight.source_message_ids.iter().copied();
    let input = CanonicalInput {
        owner_id: inflight.request_owner_user_id.to_string(),
        agent_id: request.agent_id.unwrap_or_default().to_string(),
        attachments: serde_json::json!(uploads),
        reply_context: request.reply_context.map(str::to_string),
        provenance: if continuation.is_some() {
            "reentry"
        } else {
            "new_input"
        },
        ..admission::discord_input(
            request.provider.as_str(),
            request.channel_id.get(),
            inflight.user_msg_id,
            sources,
            &inflight.user_text,
        )
    };
    let projection = PreparedEffectProjection {
        target: EffectTarget::ProviderStart {
            provider: request.provider.as_str().to_string(),
            channel,
        },
        input_hash: admission::input_hash(request.prompt),
        binding: serde_json::json!({
            "turn_nonce": inflight.turn_nonce,
            "user_msg_id": inflight.user_msg_id,
        }),
        session_key: request.session_key.map(str::to_string),
    };
    let scope = super::super::provider_dispatch::replay_scope::selected(
        request.provider,
        request.channel_id.get(),
        inflight.tmux_session_name.as_deref(),
    );
    common::begin(
        shared,
        request.provider,
        inflight,
        input,
        projection,
        continuation.map(|permit| {
            (permit, async move {
                crate::services::discord::inflight::load_inflight_state(
                    request.provider,
                    request.channel_id.get(),
                )
                .is_none()
            })
        }),
        scope,
    )
    .await
}

/// Settles a start that did not happen: a consumed request releases its claim, a deferred one
/// goes back to the front of its queue; `Err` when that custody was refused.
pub(super) async fn stop(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    inflight: &InflightTurnState,
    cancel_token: &Arc<CancelToken>,
    stop: StartStop,
) -> Result<IntakeExecution, Error> {
    let defer = crate::services::discord::live_bridge::defer_unstarted_turn;
    let (requeue, reason) = match &stop {
        StartStop::Consumed => (false, "replay_start_consumed"),
        StartStop::Deferred(why) => {
            tracing::warn!(
                channel_id = inflight.channel_id,
                why,
                "intake start deferred by its replay check"
            );
            (true, "replay_start_deferred")
        }
    };
    let outcome = if requeue {
        IntakeExecution::Deferred
    } else {
        IntakeExecution::ConsumedProtected
    };
    if inflight.intake_outbox_id().is_some() {
        defer(shared, provider, inflight, cancel_token, false, reason).await;
        return Ok(outcome);
    }
    if defer(shared, provider, inflight, cancel_token, requeue, reason).await || !requeue {
        return Ok(outcome);
    }
    Err(format!(
        "replay start deferred; channel {} refused the requeue",
        inflight.channel_id
    )
    .into())
}

#[cfg(unix)]
#[derive(Debug, thiserror::Error)]
pub(in crate::services::discord::router::message_handler) enum SetupError {
    #[error("agy previous output still has custody")]
    PreviousTurnOpen,
    #[error("agy input already settled: {0:?}")]
    AlreadySettled(SettledInput),
    #[error("timer_woken")]
    TimerWoken,
    #[error("{0}")]
    Failed(String),
}

#[cfg(unix)]
impl<T: Into<String>> From<T> for SetupError {
    fn from(error: T) -> Self {
        let reason = error.into();
        if reason == "timer_woken" {
            Self::TimerWoken
        } else {
            Self::Failed(reason)
        }
    }
}

#[cfg(unix)]
fn setup_failure_reason(error: &str) -> &'static str {
    match error {
        "agy delivery journal unavailable" => "전달 기록 판독 실패",
        "session_mismatch" => "세션 불일치(상주 릴레이 전환 대기)",
        "pending_rpc" | "activity_not_quiet" => "직전 작업 정리 중",
        "relay_ended" | "socket_unavailable" => "릴레이 프로세스 종료 또는 미응답",
        "cli_launch_failed" => "CLI 실행 실패/미발견",
        "setup_incomplete" => "세션 초기화 미완료",
        "agy recorded turn awaits custody recovery" => "세션 준비 시간 초과",
        "agy recorded execution is still unsettled" => "앞 실행 기록이 정리되지 않음",
        "agy recorded channel transition busy" => "채널 세션 전환 진행 중",
        _ => "실행 준비 중 내부 오류",
    }
}

#[cfg(unix)]
pub(in crate::services::discord::router::message_handler) async fn defer_unsettled_setup(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    state: &InflightTurnState,
    cancel: &Arc<CancelToken>,
    elapsed: std::time::Duration,
    error: SetupError,
) -> Result<IntakeExecution, Error> {
    use crate::services::discord::gateway::{DiscordGateway, TurnGateway};
    use crate::services::discord::placeholder_controller::edit_message_with_retry;
    let provider = ProviderKind::Antigravity;
    let gateway = DiscordGateway::new(http.clone(), shared.clone(), provider, None);
    let notify = |destination, existing, text: String| async move {
        if let Some(message) = existing {
            edit_message_with_retry(&gateway, destination, message, &text)
                .await
                .map(|()| message)
        } else {
            let id = state.effective_busy_followup_retry_user_msg_id();
            gateway
                .send_notice_with_nonce(destination, &text, &format!("agy-{id}"))
                .await
                .map_err(|_| "agy preservation notice failed".to_string())
        }
    };
    let timer = matches!(error, SetupError::TimerWoken);
    let result = hand_back_setup(shared, state, cancel, elapsed, error, notify).await;
    if timer && result.is_ok() {
        crate::services::discord::outbound::o_writer_io::agy::recovery::wake_timer(
            http,
            shared,
            state.channel_id,
        );
    }
    result
}

#[cfg(unix)]
pub(in crate::services::discord::router::message_handler) async fn hand_back_setup<
    F: std::future::Future<Output = Result<MessageId, String>>,
>(
    shared: &Arc<SharedData>,
    state: &InflightTurnState,
    cancel: &Arc<CancelToken>,
    elapsed: std::time::Duration,
    error: SetupError,
    notify: impl FnOnce(ChannelId, Option<MessageId>, String) -> F,
) -> Result<IntakeExecution, Error> {
    use crate::services::discord::busy_followup_retry_store as retry;
    let provider = ProviderKind::Antigravity;
    let channel = state.channel_id;
    let id = state.effective_busy_followup_retry_user_msg_id();
    let consumed = match state.intake_outbox_id() {
        Some(_) => IntakeExecution::Executed,
        None => IntakeExecution::ConsumedProtected,
    };
    let (decision, reason) = match &error {
        SetupError::AlreadySettled(settled) => {
            tracing::warn!(channel, id = state.user_msg_id, %error, "agy input is not run again");
            crate::services::discord::mailbox_finish::unwind_unstarted_turn(
                shared,
                ChannelId::new(channel),
                cancel,
            )
            .await;
            if *settled == SettledInput::Cleared {
                let text = "⚠ 이 입력은 이전 실행이 결과 없이 정리돼 다시 실행하지 않았습니다. 필요하면 다시 보내 주세요.";
                notify(ChannelId::new(channel), None, text.into()).await?;
            }
            return Ok(consumed);
        }
        SetupError::PreviousTurnOpen => (None, "앞 턴이 아직 끝나지 않음"),
        SetupError::TimerWoken => (None, "타이머 출력 게시 대기"),
        SetupError::Failed(detail) => (
            Some(retry::record_attempt(
                &provider,
                (channel, id, 0),
                &state.source_message_ids,
                elapsed,
            )),
            setup_failure_reason(detail),
        ),
    };
    tracing::warn!(channel, %error, reason, charged = decision.is_some(), "agy setup unsettled; input returns to mailbox retry");
    let defer = crate::services::discord::live_bridge::defer_unstarted_turn;
    if !defer(
        shared,
        &provider,
        state,
        cancel,
        true,
        "agy_setup_unsettled",
    )
    .await
    {
        return Err(format!("agy setup handback; channel {channel} refused the requeue").into());
    }
    let outcome = match state.intake_outbox_id() {
        Some(_) => IntakeExecution::Executed,
        None => IntakeExecution::Deferred,
    };
    match decision {
        Some(Err(error)) => tracing::warn!(channel,%error,"agy retry budget unavailable"),
        Some(Ok(decision)) if decision.capped => {
            let text = format!(
                "⚠ Antigravity 세션 정착 대기 재시도 한도({}회)에 도달해 자동 재시도를 중단했습니다. 사유: {reason}. 이 입력은 큐에 보존되지만 자동으로 실행되지 않으니 다시 보내 주세요.",
                retry::MAX_BUSY_RETRY_COUNT
            );
            let existing = decision
                .state
                .notice_bound
                .then(|| MessageId::new(decision.state.notice_message_id));
            let notice = notify(ChannelId::new(channel), existing, text).await?;
            retry::bind_notice_if_absent(&provider, channel, id, notice.get())?;
        }
        _ => {}
    }
    Ok(outcome)
}
