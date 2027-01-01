use super::channel_settings::SettingOutcome::*;
use super::channel_settings::{
    AFTER_REPLY, EFFORT_REFUSED, NEXT, SettingResult, Target, effort_saved, notices,
};
use super::effort_capability::DEFAULT_EFFORT;
use super::tui_hosted_settings;
use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::domain::provider::{SettingMethod::*, TuiSetting::*};
use crate::services::chat::SharedData;
use crate::services::chat::mailbox_probe::channel_runs_turn;
use crate::services::session_host::surface_policy::uses_relay;

pub async fn effort_save_notice(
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
    pub(in crate::services::chat) async fn set_effort(self, value: &str) -> SettingResult {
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
    if crate::services::chat::e2e_control::is_e2e_channel(channel_id) {
        return (
            Refused,
            "E2E 채널의 추론 강도는 채널 설정 파일에서 지정해요.".into(),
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
        Hosted(_) => Some(tui_hosted_settings::Command::begin(shared, channel_id).await),
    };
    let level = if remote && level.trim() == "default" {
        DEFAULT_EFFORT
    } else {
        level
    };
    let validated = super::effort::validate_effort_entry(shared, provider, channel_id, level);
    let level = match validated.await {
        Ok(level) => level,
        Err(reason) => return (Refused, format!("{EFFORT_REFUSED} {reason}")),
    };
    #[cfg(unix)]
    if method == Hosted(RelaunchTui) {
        let restart = super::effort_restart::hosted_notice;
        return restart(shared, token, channel_id, provider, level, remote).await;
    }
    if let Some(command) = command
        && !matches!(level, DEFAULT_EFFORT | "ultra")
    {
        if let Some(result) = save_dormant_effort(shared, token, channel_id, level).await {
            return effort_saved(result, level, NEXT);
        }
        return command.effort(token, level).await;
    }
    let save = super::effort::update_channel_effort;
    let result = save(shared, token, channel_id, provider, level).await;
    let applies = match method {
        AcpOption if channel_runs_turn(shared, channel_id).await => AFTER_REPLY,
        AcpOption => NEXT,
        Hosted(_) if level == DEFAULT_EFFORT => notices::NEXT_SESSION,
        Hosted(_) => return effort_saved(result, level, &notices::next_tui(provider)),
    };
    effort_saved(result, level, applies)
}

pub(super) async fn save_dormant_effort(
    shared: &std::sync::Arc<SharedData>,
    token: &str,
    channel: ChannelId,
    level: &str,
) -> Option<std::io::Result<bool>> {
    let transition = shared.session_transition_locks.lock(channel);
    let _transition = transition.lock().await;
    if !tui_hosted_settings::dormant(shared, channel).await
        && !tui_hosted_settings::started_ultra(shared, channel).await
    {
        return None;
    }
    let save = super::effort::update_channel_effort;
    Some(save(shared, token, channel, &ProviderKind::Claude, level).await)
}
