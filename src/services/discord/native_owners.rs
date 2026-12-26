use poise::serenity_prelude::ChannelId;
use std::{future::Future, pin::Pin, sync::Arc};

use crate::services::turn_orchestrator::native_settlement::{
    AttemptId, ChannelStore, ClearHostResult, ClearHostTarget, SourceSeal, StoreError,
    boot::ActivationRoot,
};

pub(in crate::services::discord) mod control;

type PortFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

type Channel = Arc<ChannelOwner>;

pub struct ChannelOwner {
    store: tokio::sync::Mutex<ChannelStore>,
    pub clear_driver: tokio::sync::Mutex<()>,
    restart_notice_retry: Arc<tokio::sync::Mutex<()>>,
    pub(in crate::services::discord) reactions: tokio::sync::Mutex<()>,
    pub(in crate::services::discord) drive: tokio::sync::Mutex<()>,
}

impl ChannelOwner {
    pub fn claim_restart_notice_retry(&self) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        self.restart_notice_retry.clone().try_lock_owned().ok()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn wait_for_restart_notice_retry_for_tests(&self) {
        let _guard = self.restart_notice_retry.lock().await;
    }

    pub async fn lock(&self) -> tokio::sync::MutexGuard<'_, ChannelStore> {
        self.store.lock().await
    }

    pub fn try_lock(
        &self,
    ) -> Result<tokio::sync::MutexGuard<'_, ChannelStore>, tokio::sync::TryLockError> {
        self.store.try_lock()
    }
}
type CommitClearHost<C> = for<'a> fn(
    &'a Arc<C>,
    ChannelId,
    &'a ChannelOwner,
    uuid::Uuid,
    ClearHostResult,
) -> PortFuture<'a, Result<(), String>>;

pub fn ended_host(
    clear: &crate::services::turn_orchestrator::native_settlement::ClearProgress,
) -> Result<Option<ClearHostTarget>, &'static str> {
    let confirmed = clear.host_result().filter(|_| clear.confirmed());
    match (confirmed, &clear.fence().host) {
        (Some(ClearHostResult::ExactEnd(exact)), Some(host)) if exact.as_ref() == host => {
            let mut ended = host.clone();
            ended.execution.state =
                crate::db::dispatched_sessions::hosted_execution::HostedState::Retired;
            Ok(Some(ended))
        }
        (Some(ClearHostResult::VerifiedAbsent), None) => Ok(None),
        _ => Err("host end not confirmed"),
    }
}

pub type IdleResult = Result<Vec<Option<ClearHostTarget>>, bool>;
type ClearIdle<C> = for<'a> fn(
    &'a Arc<poise::serenity_prelude::Http>,
    &'a Arc<C>,
    &'a [u64],
    &'a str,
) -> PortFuture<'a, IdleResult>;
pub struct NativeClearPorts<C> {
    pub idle: ClearIdle<C>,
    pub resume: for<'a> fn(&'a Arc<C>, ChannelId) -> PortFuture<'a, ()>,
    pub commit_host: CommitClearHost<C>,
}

type Drive<C> =
    for<'a> fn(&'a Arc<C>, &'a ChannelOwner, &'a AttemptId) -> PortFuture<'a, Result<bool, String>>;

type Cancel = for<'a> fn(&'a ChannelOwner, &'a AttemptId) -> PortFuture<'a, Result<(), String>>;

pub(in crate::services::discord) struct Effects<C> {
    pub(in crate::services::discord) drive: Drive<C>,
    pub(in crate::services::discord) cancel: Cancel,
}

pub struct ChannelOwners<C> {
    root: ActivationRoot,
    channels: dashmap::DashMap<u64, Arc<tokio::sync::OnceCell<Channel>>>,
    recovered: std::collections::BTreeSet<u64>,
    clear_ports: Option<NativeClearPorts<C>>,
    effects: Effects<C>,
}

impl<C> ChannelOwners<C> {
    pub(in crate::services::discord) fn with_effects(
        root: ActivationRoot,
        effects: Effects<C>,
    ) -> Result<Self, StoreError> {
        let recovered = root.channels()?.into_iter().collect();
        Ok(Self {
            root,
            channels: Default::default(),
            recovered,
            clear_ports: None,
            effects,
        })
    }

    pub fn with_clear_ports(mut self, ports: NativeClearPorts<C>) -> Self {
        self.clear_ports = Some(ports);
        self
    }

    pub(in crate::services::discord) fn clear_ports(&self) -> Option<&NativeClearPorts<C>> {
        self.clear_ports.as_ref()
    }

    pub(in crate::services::discord) async fn confirm_ended_host(
        &self,
        shared: &Arc<C>,
        channel: ChannelId,
        owner: &ChannelOwner,
        request: uuid::Uuid,
        host: ClearHostTarget,
    ) -> Result<(), String> {
        let ports = self.clear_ports().ok_or("native clear port unavailable")?;
        (ports.commit_host)(
            shared,
            channel,
            owner,
            request,
            ClearHostResult::ExactEnd(Box::new(host)),
        )
        .await
    }

    pub(in crate::services::discord) fn effects(&self) -> &Effects<C> {
        &self.effects
    }

    pub async fn existing(&self, channel: u64) -> Result<Option<Channel>, String> {
        if !self.knows(channel) {
            return Ok(None);
        }
        self.channel(channel).await.map(Some)
    }

    pub fn knows(&self, channel: u64) -> bool {
        self.recovered.contains(&channel) || self.channels.contains_key(&channel)
    }

    pub(in crate::services::discord) fn delivery_channels(
        &self,
    ) -> std::collections::BTreeSet<u64> {
        self.recovery_channels()
            .chain(self.channels.iter().map(|entry| *entry.key()))
            .collect()
    }

    pub fn has_active_turn(&self, channel: u64) -> Result<bool, StoreError> {
        if !self.knows(channel) {
            return Ok(false);
        }
        self.opened(channel)
            .and_then(|owner| {
                owner.try_lock().ok().map(|store| {
                    store
                        .settlement()
                        .attempts()
                        .any(|(_, attempt)| attempt.phase.holds_turn())
                })
            })
            .map_or_else(|| self.root.has_active_turn(channel), Ok)
    }

    pub async fn restore_detached(&self, pool: &sqlx::PgPool) {
        use crate::services::hosted_launch::runtime_marker::{Release, release};
        let Some((provider, token_hash)) = self.root.namespace().split_once('/') else {
            return;
        };
        let rows = sqlx::query_as::<_, (i64, String, String)>(
            "SELECT id, session_key, channel_id FROM sessions
         WHERE provider=$1 AND discord_token_hash=$2 AND identity_kind='discord_channel'
           AND status='disconnected' AND hosted_execution IS NULL AND instance_id IS NULL
           AND active_dispatch_id IS NULL AND session_key IS NOT NULL AND channel_id IS NOT NULL
           AND NOT replay_session_held(current_replay_receipt_id,active_dispatch_id)",
        )
        .bind(provider)
        .bind(token_hash)
        .fetch_all(pool)
        .await;
        let Ok(rows) = rows else {
            tracing::warn!("could not read detached sessions at boot");
            return;
        };
        for (id, key, channel) in rows {
            let Ok(channel) = channel.parse() else {
                continue;
            };
            let Ok(Some(owner)) = self.existing(channel).await else {
                continue;
            };
            let host = {
                let store = owner.lock().await;
                let clear = store.settlement().clear_fence();
                clear.and_then(|clear| ended_host(clear).ok().flatten())
            };
            let Some(host) = host else { continue };
            let owner = &host.execution.owner;
            if host.row == id
                && host.locator == key
                && owner.channel_id == channel.to_string()
                && owner.provider == provider
                && owner.discord_token_hash == token_hash
                && crate::config::session_hosts::local_node().as_ref() == Some(&owner.owner_node)
                && crate::config::runtime_root().as_deref() == Some(owner.runtime_root.as_ref())
                && let Err(error) = release(&host.execution, Release::Detached).await
            {
                tracing::warn!(%error, "detached host marker retained");
            }
        }
    }

    pub fn recovery_channels(&self) -> impl Iterator<Item = u64> + '_ {
        self.recovered.iter().copied()
    }

    pub async fn channel(&self, channel: u64) -> Result<Channel, String> {
        let cell = self.channels.entry(channel).or_default().clone();
        let root = self.root.clone();
        cell.get_or_try_init(|| async move {
            let store = tokio::task::spawn_blocking(move || root.open(channel))
                .await
                .map_err(|error| error.to_string())?
                .map_err(|error| format!("{error:?}"))?;
            Ok(Arc::new(ChannelOwner {
                store: tokio::sync::Mutex::new(store),
                clear_driver: Default::default(),
                restart_notice_retry: Default::default(),
                drive: Default::default(),
                reactions: Default::default(),
            }))
        })
        .await
        .cloned()
    }

    pub(in crate::services::discord) async fn episode(
        &self,
        channel: u64,
        generation: u64,
        message: u64,
        same_nonce: impl Fn(&str) -> bool,
    ) -> Result<Option<bool>, String> {
        let Some(owner) = self.existing(channel).await? else {
            return Ok(None);
        };
        let store = owner.lock().await;
        Ok(owns_attempt(&store, generation, message, same_nonce))
    }

    pub(in crate::services::discord) fn activation_root(&self) -> ActivationRoot {
        self.root.clone()
    }

    pub(in crate::services::discord) async fn seal_execution(
        &self,
        channel: u64,
        logical: &str,
        nonce: &str,
    ) -> Result<(), String> {
        use crate::services::tui_o::shadow::capture::SourceCapture;
        let Some(owner) = self.existing(channel).await? else {
            return Ok(());
        };
        let candidates = owner.lock().await.source_bindings(logical, nonce);
        for (id, binding) in candidates {
            let source = crate::services::tui_o::shadow::SourceId {
                session_id: binding.session.clone(),
                path: std::path::PathBuf::from(&id.path),
                dev: binding.file[0],
                ino: id.ino,
            };
            let seal = tokio::task::spawn_blocking(move || {
                let through = std::fs::metadata(&source.path)?.len();
                let capture = SourceCapture::open(source, through)?;
                let digest = capture.prefix_hash();
                if capture.verify_eof(through, &digest)?.dev != binding.file[0] {
                    return Err(std::io::Error::other("native source device changed"));
                }
                Ok(SourceSeal {
                    binding,
                    through,
                    digest,
                })
            })
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())?;
            owner
                .lock()
                .await
                .seal_source(id, seal)
                .await
                .map_err(|error| format!("{error:?}"))?;
        }
        Ok(())
    }

    pub fn opened(&self, channel: u64) -> Option<Channel> {
        self.channels.get(&channel)?.get().cloned()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn seal_execution_for_tests(
        &self,
        channel: u64,
        logical: &str,
        nonce: &str,
    ) -> Result<(), String> {
        self.seal_execution(channel, logical, nonce).await
    }
}

fn owns_attempt(
    store: &ChannelStore,
    generation: u64,
    message: u64,
    same_nonce: impl Fn(&str) -> bool,
) -> Option<bool> {
    store
        .settlement()
        .attempts()
        .filter_map(|(_, attempt)| {
            let episode = attempt.attribution.as_ref()?.owning_episode.as_ref()?;
            (episode.generation == generation
                && (message == 0 || episode.user_message_id == message)
                && same_nonce(&episode.turn_nonce))
            .then(|| attempt.phase.holds_turn())
        })
        .reduce(|left, right| left || right)
}
