use super::super::super::SharedData;
use super::super::channel_settings::{SettingOutcome::*, SettingResult, Target};
use super::super::effort_capability::DEFAULT_EFFORT;
use super::hosted_settings;
use crate::domain::ids::ChannelId;
use crate::domain::provider::{SettingMethod::*, TuiSetting::*};
use crate::services::provider::ProviderKind;
use crate::services::session_host::{SettingError, surface_policy::uses_relay};

pub(super) const COMPACT: &str = "/compact";

pub(in crate::services::discord::commands) async fn effort_save_notice(
    shared: &std::sync::Arc<SharedData>,
    token: &str,
    channel_id: ChannelId,
    provider: &ProviderKind,
    level: &str,
) -> String {
    save_effort(shared, token, channel_id, provider, level, false)
        .await
        .1
}

impl Target<'_> {
    pub(in crate::services::discord) async fn set_effort(self, value: &str) -> SettingResult {
        let provider = &self.shared.provider;
        save_effort(self.shared, self.token, self.channel, provider, value, true).await
    }
}

pub(super) async fn save_effort(
    shared: &std::sync::Arc<SharedData>,
    token: &str,
    channel_id: ChannelId,
    provider: &ProviderKind,
    level: &str,
    remote: bool,
) -> SettingResult {
    if super::super::super::e2e_control::is_e2e_channel(channel_id) {
        return (
            Refused,
            "E2E 채널의 effort는 채널 설정 파일에서 지정합니다.".into(),
        );
    }
    let method = match provider.session_feature(|f| f.effort) {
        Ok(_) if uses_relay(provider, channel_id.get()) => AcpOption,
        Ok(method) => method,
        Err(reason) => return (Refused, reason.into()),
    };
    let command = match method {
        AcpOption => None,
        #[cfg(unix)]
        Hosted(RelaunchTui) => None,
        Hosted(_) => Some(hosted_settings::Command::begin(shared, channel_id).await),
    };
    let level = if remote && level.trim() == "default" {
        DEFAULT_EFFORT
    } else {
        level
    };
    let validated =
        super::super::config::validate_effort_entry(shared, provider, channel_id, level);
    let level = match validated.await {
        Ok(level) => level,
        Err(reason) => return (Refused, format!("effort를 바꾸지 않았습니다: {reason}")),
    };
    #[cfg(unix)]
    if method == Hosted(RelaunchTui) {
        let restart = super::super::effort_restart::hosted_notice;
        return restart(shared, token, channel_id, provider, level, remote).await;
    }
    if let Some(command) = command
        && !matches!(level, DEFAULT_EFFORT | "ultra")
    {
        return match save_dormant_effort(shared, token, channel_id, level).await {
            Some(result) => super::super::channel_settings::effort_saved(
                result,
                level,
                "다음 글부터 적용됩니다.",
            ),
            None => match command.effort(token, level).await {
                Ok(note) => (
                    Applied,
                    format!("effort 설정을 적용했습니다: `{level}`.{note}"),
                ),
                Err(error) => {
                    let (outcome, told) = match error {
                        SettingError::NotSent(_) => (Refused, "effort를 바꾸지 않았습니다"),
                        SettingError::Unconfirmed(_) => (Failed, "effort 적용 미확인"),
                    };
                    let why = hosted_settings::with_next_step(error);
                    (outcome, format!("{told}: {why}"))
                }
            },
        };
    }
    let applies = match method {
        AcpOption => "다음 턴부터 적용됩니다.",
        Hosted(_) if level == DEFAULT_EFFORT => "다음 세션부터 적용됩니다.",
        Hosted(_) => "다음 Claude TUI 기동부터 적용합니다.",
    };
    let result =
        super::super::config::update_channel_effort(shared, token, channel_id, provider, level)
            .await;
    super::super::channel_settings::effort_saved(result, level, applies)
}

pub(super) async fn save_dormant_effort(
    shared: &std::sync::Arc<SharedData>,
    token: &str,
    channel: ChannelId,
    level: &str,
) -> Option<std::io::Result<bool>> {
    let transition = shared.session_transition_locks.lock(channel);
    let _transition = transition.lock().await;
    if !hosted_settings::dormant(shared, channel).await
        && !hosted_settings::started_ultra(shared, channel).await
    {
        return None;
    }
    let save = super::super::config::update_channel_effort;
    Some(save(shared, token, channel, &ProviderKind::Claude, level).await)
}

#[cfg(any(unix, test))]
pub(super) fn prompt_ready_timeout_notice(provider: &ProviderKind) -> String {
    let name = COMPACT;
    let provider = provider.display_name();
    format!(
        "{name} 명령을 전달하지 않았습니다. {provider}의 입력 준비를 기다리다 시간이 초과됐습니다. 자동 재시도하지 않으니 현재 작업이 끝난 뒤 {name} 명령을 다시 실행해 주세요."
    )
}

pub(super) fn live_session_required_notice(provider: &ProviderKind) -> String {
    let provider = provider.display_name();
    let name = COMPACT;
    format!(
        "{name} needs a live {provider} session for this channel. Start or resume the {provider} session first."
    )
}
