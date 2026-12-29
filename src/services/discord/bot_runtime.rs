#[cfg(any(test, feature = "test-support"))]
use super::fs;
use super::{
    Arc, AtomicUsize, ChannelId, Duration, MessageId, Ordering, ProviderKind, SharedData,
    runtime_store,
};

pub const UPLOAD_CLEANUP_INTERVAL: Duration = Duration::from_secs(60 * 60);

pub const UPLOAD_MAX_AGE: Duration = Duration::from_secs(3 * 24 * 60 * 60);

pub const RESTART_REPORT_FLUSH_INTERVAL: Duration = Duration::from_secs(1);

pub const DEFERRED_RESTART_POLL_INTERVAL: Duration = Duration::from_secs(10);

pub fn advance_last_message_checkpoint(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    message_id: MessageId,
) -> u64 {
    let message_id = message_id.get();
    let checkpoint = *shared
        .last_message_ids
        .entry(channel_id)
        .and_modify(|current| *current = (*current).max(message_id))
        .or_insert(message_id);
    runtime_store::save_last_message_id(provider.as_str(), channel_id.get(), checkpoint);
    checkpoint
}

pub fn persist_last_message_checkpoints(shared: &SharedData, provider: &ProviderKind) {
    let ids = shared
        .last_message_ids
        .iter()
        .map(|entry| (entry.key().get(), *entry.value()))
        .collect();
    runtime_store::save_all_last_message_ids(provider.as_str(), &ids);
}

#[cfg(any(test, feature = "test-support"))]
pub fn check_deferred_restart(shared: &SharedData) {
    if !shared
        .restart
        .restart_pending
        .load(std::sync::atomic::Ordering::Relaxed)
    {
        return;
    }
    if shared
        .restart
        .shutdown_counted
        .compare_exchange(
            false,
            true,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Relaxed,
        )
        .is_err()
    {
        return;
    }
    if shared
        .restart
        .shutdown_remaining
        .fetch_sub(1, std::sync::atomic::Ordering::AcqRel)
        != 1
    {
        return;
    }
    let version = crate::config::runtime_root()
        .map(|root| root.join("restart_pending"))
        .and_then(|marker| {
            let version = fs::read_to_string(&marker).unwrap_or_default();
            let _ = fs::remove_file(&marker);
            Some(version)
        })
        .unwrap_or_default();
    let version = version.trim();
    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::info!(target: "agentdesk::services::discord", "  [{ts}] 🔄 Deferred restart quick-exit requested for v{version}");
    std::process::exit(0);
}

pub fn saturating_decrement_counter(counter: &AtomicUsize) -> bool {
    counter
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            current.checked_sub(1)
        })
        .is_ok()
}

pub fn saturating_decrement_global_active(shared: &SharedData) -> bool {
    super::saturating_decrement_counter(shared.restart.global_active.as_ref())
}

pub fn increment_global_active(shared: &SharedData, reason: &str) -> usize {
    increment_counter(shared.restart.global_active.as_ref(), reason)
}

pub fn increment_counter(counter: &AtomicUsize, reason: &str) -> usize {
    let next = counter.fetch_add(1, Ordering::Relaxed) + 1;
    tracing::debug!(
        target: "agentdesk::global_active",
        reason,
        global_active = next,
        "global_active increment"
    );
    next
}

pub struct Data {
    pub shared: Arc<SharedData>,
    pub token: String,
    pub provider: ProviderKind,
}

impl SharedData {
    pub(super) async fn channel_runtime(
        &self,
        channel: ChannelId,
        provider: &ProviderKind,
    ) -> Result<Data, Error> {
        use crate::services::channel_roles::config_projection::{
            channel_name, known_thread_parent,
        };
        let parent = known_thread_parent(channel)
            .map(ChannelId::new)
            .unwrap_or(channel);
        let name = channel_name(parent.get());
        let role = super::settings::direct_role_binding(parent, name.as_deref())
            .ok_or("채널에 등록된 에이전트가 없어요.")?;
        let registry = self
            .health_registry()
            .ok_or("봇 연결을 확인하지 못했어요.")?;
        let mut selected = None;
        for shared in registry.all_shared_for_provider(provider).await {
            let settings = shared.settings.read().await;
            if !super::settings::bot_settings_allow_channel(&settings, parent)
                || settings.agent.as_deref().is_some_and(|a| {
                    !a.trim().is_empty() && !a.trim().eq_ignore_ascii_case(&role.role_id)
                })
            {
                continue;
            }
            drop(settings);
            if selected.is_some() {
                return Err("채널에 사용할 봇이 둘 이상이에요.".into());
            }
            let token = shared
                .http
                .cached_bot_token
                .get()
                .ok_or("봇이 준비되지 않았어요.")?
                .clone();
            selected = Some(Data {
                shared,
                token,
                provider: provider.clone(),
            });
        }
        selected.ok_or_else(|| "선택한 AI의 봇이 채널에 연결되지 않았어요.".into())
    }
}
impl Data {
    pub(super) async fn authorized_target(
        &self,
        channel: ChannelId,
        user: crate::domain::ids::UserId,
        name: &str,
        provider: &ProviderKind,
    ) -> Result<Self, Error> {
        let data = self.shared.channel_runtime(channel, provider).await?;
        if !super::check_auth(user, name, &data.shared, &data.token).await {
            return Err("선택한 AI를 사용할 권한이 없어요.".into());
        }
        Ok(data)
    }

    pub(super) async fn selected(
        &self,
        channel: ChannelId,
        parent: ChannelId,
        stop: bool,
    ) -> Result<Option<Self>, Error> {
        let Some(pool) = self.shared.pg_pool.as_ref() else {
            return Ok(None);
        };
        let provider =
            crate::db::agents::channel_ai(pool, channel.get(), parent.get(), &self.provider, None)
                .await?;
        super::queue_io::input_owner::ingress::transfer(&self.shared, channel).await?;
        let provider = if stop
            && let Some((_, Some(answering))) =
                crate::db::agents::channel_selection(pool, channel.get()).await?
        {
            answering
        } else {
            provider
        };
        if provider == self.provider {
            return Ok(None);
        }
        self.shared
            .channel_runtime(channel, &provider)
            .await
            .map(Some)
    }

    pub(super) async fn choose(
        &self,
        channel: ChannelId,
        target: &ProviderKind,
    ) -> Result<(), Error> {
        let pool = self
            .shared
            .pg_pool
            .as_ref()
            .ok_or("채널 저장소가 없습니다.")?;
        let id = channel.get();
        crate::db::agents::channel_ai(pool, id, id, &self.provider, Some(target)).await?;
        super::queue_io::input_owner::ingress::transfer(&self.shared, channel).await?;
        Ok(())
    }
}

pub fn mark_reconcile_complete(shared: &SharedData) {
    let duration_ms = shared.restart.recovery_started_at.elapsed().as_millis();
    let duration_ms = duration_ms.min(u64::MAX as u128) as u64;
    let _ = shared.restart.recovery_duration_ms.compare_exchange(
        0,
        duration_ms,
        std::sync::atomic::Ordering::AcqRel,
        std::sync::atomic::Ordering::Relaxed,
    );
    let restart = &shared.restart;
    restart.reconcile_done.store(true, Ordering::Release);
    restart.intake_worker_lifecycle.reconciled.notify_waiters();
}

#[cfg(all(target_os = "linux", any(test, feature = "test-support")))]
pub fn mark_reconcile_complete_for_test(shared: &SharedData) {
    mark_reconcile_complete(shared);
}

pub type Error = Box<dyn std::error::Error + Send + Sync>;
