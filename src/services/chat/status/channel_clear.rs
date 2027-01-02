use super::runtime_resolve::resolve_existing_channel_runtime;
use super::{ChannelId, HealthRegistry, ProviderKind};
use crate::domain::outbound::intent::direct_intent;
use crate::services::chat::actions::{
    ClearCommand,
    channel_settings::{ChannelSetting, SettingResult, Target},
    control::clear_audit::ClearRequester,
};
use crate::services::chat::models::{
    launch::channel_overrides, selectable_models, settings::set_model,
};
use crate::services::chat::queue::input_owner::ingress;
use crate::services::chat::settings::{SettingsChannel, resolve_role_binding};
use crate::services::chat::shared_state::TurnIo;
use crate::services::chat::{Data, SharedData};
#[cfg(unix)]
use crate::services::session_host::terminal_choice::Mode;
use std::sync::Arc;

#[derive(Debug, serde::Serialize)]
pub struct ChannelClearOutcome {
    pub cleared: bool,
    pub refused: bool,
    pub turn_stopped: bool,
    pub discarded_count: Option<usize>,
    pub failed: Vec<String>,
    pub reason: Option<String>,
    pub provider: String,
    pub notice: String,
    pub notice_message_id: Option<String>,
}

impl SharedData {
    pub(in crate::services::chat) async fn inherited_overrides(
        &self,
        channel: ChannelId,
    ) -> (Option<String>, Option<String>) {
        use crate::services::channel_roles::config_projection::inherited_settings_parent;
        use crate::services::chat::{
            actions::session_owner::remote_clear_owner, e2e_channels::is_e2e_channel,
        };
        use crate::services::routines::discord_port::forward_receipt;

        let provider = &self.provider;
        let read = async {
            let parent = inherited_settings_parent(channel).map(|(parent, _)| parent);
            let Some(parent) = parent.filter(|parent| !is_e2e_channel(*parent)) else {
                return Ok((None, None));
            };
            if let Some(pool) = &self.pg_pool
                && let Some(node) = remote_clear_owner(self, pool, provider, parent).await?
            {
                let path = format!("/api/channels/{parent}/settings");
                let view: ChannelSettingsView = forward_receipt(pool, &node, &path).await?;
                anyhow::ensure!(
                    view.provider == provider.as_str(),
                    "parent provider differs"
                );
                return Ok((view.model, view.effort));
            }
            self.check_settings_owner(provider, parent).await?;
            Ok(channel_overrides(self, parent).await)
        };
        read.await.unwrap_or_else(|error: anyhow::Error| {
            tracing::warn!(%channel, %error, "parent settings unread");
            (None, None)
        })
    }
}

#[derive(serde::Deserialize, serde::Serialize)]
pub struct ChannelSettingsView {
    channel_id: ChannelId,
    pub provider: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    available_models: Vec<String>,
}

#[derive(Debug)]
pub enum ChannelClearError {
    ProviderUnknown,
    Runtime(String),
}

pub(super) enum ClearScope<'a> {
    Channel(&'a HealthRegistry),
    Provider,
    Forwarded(&'static str),
}

impl HealthRegistry {
    pub async fn invalidate_selector(
        &self,
        row: &crate::db::dispatched_sessions::SelectorClear,
    ) -> Result<(), String> {
        let provider = ProviderKind::from_str(&row.provider).ok_or("unknown selector provider")?;
        let id = row
            .channel
            .as_deref()
            .and_then(|id| id.parse::<u64>().ok())
            .filter(|id| *id != 0)
            .ok_or("invalid selector channel")?;
        let channel = ChannelId::new(id);
        let mut candidates = self.all_shared_for_provider(&provider).await;
        if let Some(token) = row.token.as_deref().filter(|token| !token.is_empty()) {
            candidates.retain(|shared| shared.token_hash == token);
        }
        let bots =
            super::runtime_resolve::find_channel_bots(&candidates, channel, None, &provider).await;
        let (shared, _) = bots?.for_existing()?;
        let mut core = shared.core.lock().await;
        let session = core.sessions.get_mut(&channel);
        let current = session
            .as_ref()
            .and_then(|session| session.session_id.as_ref());
        if current.is_some() && current != row.shared.as_ref() && current != row.raw.as_ref() {
            return Ok(());
        }
        if let Some(session) = session {
            session.clear_provider_session();
        }
        Ok(())
    }

    #[tracing::instrument(skip_all, fields(%channel_id), err(Debug, level = "warn"))]
    pub async fn clear_channel(
        &self,
        channel_id: ChannelId,
        provider: Option<&str>,
        actor: &str,
        reason: String,
        forwarded: Option<&'static str>,
        bot: Option<&str>,
    ) -> Result<ChannelClearOutcome, ChannelClearError> {
        use crate::db::session_transcripts::{at_clear_request, clear_request_floor};
        let floor = clear_request_floor();
        if forwarded.is_some()
            && let Some(kind) = provider.and_then(ProviderKind::from_str)
        {
            let workers = self.all_shared_for_provider(&kind).await;
            let workers = workers
                .into_iter()
                .filter(|w| bot.is_none_or(|id| id == w.token_hash));
            Self::discover_thread(channel_id, workers.filter_map(|w| w.turn_io(channel_id)))
                .await?;
        }
        let mut kind = self.channel_provider(channel_id, provider).await?;
        let scope = if provider.is_none() && forwarded.is_none() && bot.is_none() {
            let id = channel_id.get();
            let parent = crate::services::chat::session_runtime::known_thread_parent(channel_id)
                .unwrap_or(id);
            let workers = self.provider_runtimes().await;
            let pool = workers.iter().find_map(|worker| worker.pg_pool.as_ref());
            let ai = crate::db::agents::shared_channel_providers(pool, id, parent)
                .await
                .map_err(|error| ChannelClearError::Runtime(error.to_string()))?;
            if let Some(current) = ai.chosen.into_iter().next() {
                kind = current;
            }
            ClearScope::Channel(self)
        } else {
            forwarded.map_or(ClearScope::Provider, ClearScope::Forwarded)
        };
        let (io, shared) = resolve_existing_channel_runtime(self, channel_id, &kind)
            .await
            .map_err(ChannelClearError::Runtime)?;
        if bot.is_some_and(|token| token != shared.token_hash) {
            return Err(ChannelClearError::Runtime("owner".into()));
        }
        let clear = Self::clear_resolved_target(&io, &shared, channel_id, actor, reason, scope);
        Ok(at_clear_request(floor, clear).await)
    }

    async fn discover_thread(
        channel: ChannelId,
        clients: impl Iterator<Item = TurnIo>,
    ) -> Result<(), ChannelClearError> {
        let mut checked = Ok(());
        for io in clients {
            checked = ingress::command_thread(&io, channel).await;
            if checked.is_ok() {
                break;
            }
        }
        checked.map_err(|error| ChannelClearError::Runtime(error.to_string()))
    }

    async fn channel_provider(
        &self,
        channel_id: ChannelId,
        provider: Option<&str>,
    ) -> Result<ProviderKind, ChannelClearError> {
        if let Some(name) = provider {
            return ProviderKind::from_str(name).ok_or(ChannelClearError::ProviderUnknown);
        }
        let binding = || {
            resolve_role_binding(&SettingsChannel::of(channel_id, None)).and_then(|b| b.provider)
        };
        if let Some(provider) = binding() {
            return Ok(provider);
        }
        let workers = self.provider_runtimes().await.into_iter();
        Self::discover_thread(channel_id, workers.filter_map(|w| w.turn_io(channel_id))).await?;
        binding().ok_or(ChannelClearError::ProviderUnknown)
    }

    pub async fn channel_runtime(
        &self,
        channel_id: ChannelId,
        provider: Option<&str>,
    ) -> Result<(TurnIo, Arc<SharedData>), ChannelClearError> {
        let provider = self.channel_provider(channel_id, provider).await?;
        resolve_existing_channel_runtime(self, channel_id, &provider)
            .await
            .map_err(ChannelClearError::Runtime)
    }

    async fn settings_runtime(
        &self,
        channel: ChannelId,
    ) -> Result<(TurnIo, Data), ChannelClearError> {
        let (io, shared) = self.channel_runtime(channel, None).await?;
        let provider = shared.settings_provider(channel, &shared.provider).await;
        if provider != shared.provider {
            return Err(ChannelClearError::Runtime(
                "channel provider mismatch".into(),
            ));
        }
        let token =
            shared.http.cached_bot_token.get().cloned().ok_or_else(|| {
                ChannelClearError::Runtime("channel credentials unavailable".into())
            })?;
        let data = Data {
            shared,
            provider,
            token,
        };
        Ok((io, data))
    }

    #[cfg(unix)]
    pub async fn thread_mode(
        &self,
        channel: ChannelId,
        enabled: Option<bool>,
        confirm_new: bool,
        actor: &str,
    ) -> Result<(ProviderKind, Option<Mode>, String), ChannelClearError> {
        use crate::services::chat::actions::mode_switch::{TuiMode, apply};
        let (io, data) = self.settings_runtime(channel).await?;
        let mode = enabled.map(|on| match (on, confirm_new) {
            (false, _) => TuiMode::Off,
            (true, true) => TuiMode::OnNew,
            (true, false) => TuiMode::On,
        });
        let by = (
            uuid::Uuid::new_v4().to_string(),
            "POST /api/channels/{id}/mode",
            actor,
        );
        let notice = std::sync::Mutex::new(String::new());
        let say = |text| {
            *notice.lock().unwrap() = text;
            std::future::ready(Ok(()))
        };
        let result = apply(&data, (io, channel, None), by, mode, async { Ok(()) }, say)
            .await
            .map_err(|e| ChannelClearError::Runtime(e.to_string()))?;
        Ok((data.provider, result, notice.into_inner().unwrap()))
    }

    pub async fn read_channel_settings(
        &self,
        channel: ChannelId,
    ) -> Result<ChannelSettingsView, ChannelClearError> {
        let (_, data) = self.settings_runtime(channel).await?;
        let (model, effort) = channel_overrides(&data.shared, channel).await;
        let provider = data.provider.as_str().to_owned();
        let available_models = tokio::task::spawn_blocking(move || {
            selectable_models(&data.provider)
                .map(|entry| entry.value.into_owned())
                .collect()
        })
        .await
        .map_err(|_| ChannelClearError::Runtime("model catalog unavailable".into()))?;
        Ok(ChannelSettingsView {
            channel_id: channel,
            provider,
            model,
            effort,
            available_models,
        })
    }

    pub async fn channel_settings(
        &self,
        channel: ChannelId,
        setting: ChannelSetting,
    ) -> Result<(ProviderKind, SettingResult), ChannelClearError> {
        let (_, data) = self.settings_runtime(channel).await?;
        let target = Target {
            shared: &data.shared,
            token: &data.token,
            channel,
        };
        let result = match setting {
            ChannelSetting::Effort(value) => target.set_effort(&value).await,
            ChannelSetting::Model(value) => set_model(target, value).await,
        };
        Ok((data.provider, result))
    }

    pub(super) async fn clear_resolved_target(
        io: &TurnIo,
        shared: &std::sync::Arc<SharedData>,
        channel_id: ChannelId,
        actor: &str,
        reason: String,
        scope: ClearScope<'_>,
    ) -> ChannelClearOutcome {
        let command = match scope {
            ClearScope::Forwarded(command) => ClearCommand::Forwarded(command),
            _ => ClearCommand::Http { reason },
        };
        let result = if let ClearScope::Channel(registry) = scope {
            command
                .clear_open(
                    io,
                    channel_id,
                    ClearRequester::Http {
                        registry,
                        selected: shared,
                        actor,
                    },
                )
                .await
        } else {
            command
                .run(io, shared, &shared.provider, channel_id, actor)
                .await
        };
        let (cleared, refused, turn_stopped, discarded_count, failed, notice, reason) = match result
        {
            Ok(report) => {
                let cleared = report.confirmed();
                let reason = report
                    .warning()
                    .or_else(|| (!cleared).then(|| report.reply()));
                let (stopped, count) = (report.stopped_turn(), report.discarded_count());
                let failed = report.failed_writes();
                (
                    cleared,
                    false,
                    stopped,
                    count,
                    failed,
                    report.reply(),
                    reason,
                )
            }
            Err(error) => {
                let error = error.to_string();
                (
                    false,
                    true,
                    false,
                    None,
                    Vec::new(),
                    error.clone(),
                    Some(error),
                )
            }
        };
        if !cleared {
            tracing::warn!(%channel_id, refused, ?failed, ?reason, "channel clear not confirmed");
        }
        let posted = if matches!(scope, ClearScope::Forwarded(_)) {
            None
        } else {
            shared.deliver(direct_intent(channel_id, &notice, false)).await.inspect_err(|error| {
                tracing::warn!(channel_id = channel_id.get(), %error, "clear notice not posted");
            }).ok().flatten()
        };
        ChannelClearOutcome {
            cleared,
            refused,
            turn_stopped,
            discarded_count,
            failed,
            reason,
            provider: shared.provider.as_str().to_string(),
            notice,
            notice_message_id: posted.map(|message| message.get().to_string()),
        }
    }
}
