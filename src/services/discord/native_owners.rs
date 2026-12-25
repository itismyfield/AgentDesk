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

pub struct NativeClearPorts<C> {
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
    pub(in crate::services::discord) unwitnessed: std::sync::Mutex<std::collections::BTreeSet<u64>>,
    pub(in crate::services::discord) release_watch:
        std::sync::OnceLock<super::pg_wakeup::NativeReleaseWatch>,
    clear_ports: Option<NativeClearPorts<C>>,
    effects: Effects<C>,
}

impl<C> ChannelOwners<C> {
    pub(in crate::services::discord) fn with_effects(
        root: ActivationRoot,
        effects: Effects<C>,
    ) -> Result<Self, StoreError> {
        let recovered: std::collections::BTreeSet<_> = root.channels()?.into_iter().collect();
        Ok(Self {
            root,
            channels: Default::default(),
            unwitnessed: std::sync::Mutex::new(recovered.clone()),
            release_watch: Default::default(),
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

    pub(in crate::services::discord) fn holds_episode(
        &self,
        channel: u64,
        generation: u64,
        message: u64,
        same_nonce: impl Fn(&str) -> bool,
    ) -> bool {
        match self.opened(channel) {
            Some(owner) => owner.try_lock().map_or(true, |store| {
                owns_attempt(&store, generation, message, same_nonce).is_some()
            }),
            None => self.knows(channel),
        }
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
