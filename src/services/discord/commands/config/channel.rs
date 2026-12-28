use std::sync::Arc;

use super::super::super::SharedData;
use super::super::super::model_catalog::launch::same_model_override;
use super::super::super::settings::{
    SettingsChannel, load_last_session_path_async, resolve_role_binding,
};
use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;

pub(super) fn session_reset_required_for_model_change(
    provider: &ProviderKind,
    current_override: Option<&str>,
    next_override: Option<&str>,
) -> bool {
    if same_model_override(current_override, next_override) {
        return false;
    }

    if next_override.is_none() {
        return !provider.default_model_behavior().resume_without_reset;
    }

    true
}

pub(in crate::services::discord) async fn channel_target(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    provider: &ProviderKind,
    channel_name_hint: Option<String>,
) -> (ProviderKind, Option<String>) {
    let session_channel_name = {
        let data = shared.core.lock().await;
        data.sessions
            .get(&channel_id)
            .and_then(|session| session.channel_name.clone())
    };
    let channel_name = session_channel_name.or(channel_name_hint);
    let provider = resolve_role_binding(&SettingsChannel::of(channel_id, channel_name.as_deref()))
        .and_then(|binding| binding.provider)
        .unwrap_or_else(|| provider.clone());
    (provider, channel_name)
}

pub(in crate::services::discord) fn session_toggle_reset_line(reset_pending: bool) -> &'static str {
    if reset_pending {
        "다음 사용자 턴 시작 전 세션 리셋이 필요합니다(맥락 소실). 리셋 후 새 세션에 반영됩니다."
    } else {
        "현재 세션을 유지하며 다음 사용자 턴부터 반영됩니다."
    }
}

pub(in crate::services::discord) async fn current_working_dir(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
) -> Option<String> {
    let deadline = crate::utils::bridge_deadline::current();
    if let Some(path) = {
        let data = shared.core.lock().await;
        data.sessions
            .get(&channel_id)
            .and_then(|session| session.current_path.clone())
    } {
        return Some(path);
    }

    load_last_session_path_async(
        shared.pg_pool.as_ref(),
        &shared.token_hash,
        channel_id.get(),
        deadline,
    )
    .await
}
