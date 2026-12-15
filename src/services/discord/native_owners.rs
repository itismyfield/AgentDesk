use poise::serenity_prelude::ChannelId;
use std::{future::Future, pin::Pin, sync::Arc};

use crate::services::turn_orchestrator::native_settlement::{
    AttemptId, ChannelStore, ClearHostResult, SourceBinding, SourceGrant, SourceId, SourceRelease,
    SourceSeal, StoreError, boot::ActivationRoot,
};

pub(in crate::services::discord) mod control;

type PortFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

type Channel = Arc<ChannelOwner>;

pub struct ChannelOwner {
    store: tokio::sync::Mutex<ChannelStore>,
    pub(in crate::services::discord) drive: tokio::sync::Mutex<()>,
}

impl ChannelOwner {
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

pub struct ChannelOwners<C, E> {
    root: ActivationRoot,
    channels: dashmap::DashMap<u64, Arc<tokio::sync::OnceCell<Channel>>>,
    recovered: std::collections::BTreeSet<u64>,
    clear_ports: Option<NativeClearPorts<C>>,
    effects: E,
}

impl<C, E> ChannelOwners<C, E> {
    pub(in crate::services::discord) fn with_effects(
        root: ActivationRoot,
        effects: E,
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

    pub(in crate::services::discord) fn effects(&self) -> &E {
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
                drive: Default::default(),
            }))
        })
        .await
        .cloned()
    }

    pub(in crate::services::discord) async fn bind_source(
        &self,
        channel: u64,
        attempt: &AttemptId,
        source: crate::domain::human_input::native_source::Source,
        ordinal: u64,
    ) -> Result<(), String> {
        use crate::services::tui_o::shadow::capture::SourceCapture;
        let root = self.root.clone();
        let key = SourceId {
            path: source
                .transcript
                .to_str()
                .ok_or("native source path is not UTF-8")?
                .to_owned(),
            ino: source.file[1],
        };
        let logical = source.target["owner"]
            .as_str()
            .ok_or("native source owner missing")?;
        let nonce = source.target["execution_nonce"]
            .as_str()
            .ok_or("native source nonce missing")?;
        if attempt.namespace != root.namespace() {
            return Err("native source namespace changed".into());
        }
        let binding = SourceBinding {
            namespace: attempt.namespace.clone(),
            channel,
            logical: logical.into(),
            nonce: nonce.into(),
            ordinal,
            session: source.session_id.clone(),
            file: source.file,
            start: source.offset,
        };
        let owner = self.channel(channel).await?;
        if owner
            .lock()
            .await
            .source_route(&key)
            .is_some_and(|route| route.release.is_none())
        {
            return owner
                .lock()
                .await
                .bind_exact_source(
                    attempt,
                    source,
                    ordinal,
                    binding.start,
                    Some((binding, None)),
                )
                .await
                .map_err(|error| format!("{error:?}"));
        }
        let attempt = attempt.clone();
        let device = binding.file[0];
        let lock_key = root.source_lock_key(&key);
        let runtime = tokio::runtime::Handle::current();
        let prior = {
            let root = root.clone();
            let key = key.clone();
            let lock_key = lock_key.clone();
            let session = binding.session.clone();
            tokio::task::spawn_blocking(move || {
                crate::services::session_host::with_session_temp_source_authority(&lock_key, || {
                    root.source_route(&key, device, &session)
                })
                .map_err(|error| format!("{error:?}"))
            })
            .await
            .map_err(|error| error.to_string())??
        };
        let predecessor = match &prior {
            Some((_, route)) if route.binding.namespace != attempt.namespace => {
                return Err("native source is owned by another token namespace".into());
            }
            Some((_, route)) if route.binding.channel != channel => {
                Some(self.channel(route.binding.channel).await?)
            }
            _ => None,
        };
        tokio::task::spawn_blocking(move || {
            crate::services::session_host::with_session_temp_source_authority(
                &lock_key,
                move || {
                    let newest = root
                        .source_route(&key, binding.file[0], &binding.session)
                        .map_err(|error| format!("{error:?}"))?;
                    if prior != newest {
                        return Err("native source ownership changed".into());
                    }
                    runtime.block_on(async move {
                        let first = newest.is_none();
                        if let Some((old_key, old)) = newest {
                            if old.binding.channel == channel {
                                if old_key != key || old.release.is_some() {
                                    return Err(
                                        "native source cannot reenter its closed ownership".into(),
                                    );
                                }
                            } else {
                                let predecessor =
                                    predecessor.ok_or("native predecessor unavailable")?;
                                let sealed =
                                    old.seal.ok_or("native source predecessor is still open")?;
                                let release = SourceRelease {
                                    serial: old.serial,
                                    from: old.binding.clone(),
                                    to: binding.clone(),
                                    to_attempt: attempt.clone(),
                                    through: sealed.through,
                                    digest: sealed.digest,
                                };
                                if old.release.as_ref().is_some_and(|saved| saved != &release)
                                    || source.offset < release.through
                                {
                                    return Err("native source handoff coordinate changed".into());
                                }
                                let witness = crate::services::tui_o::shadow::SourceId {
                                    session_id: source.session_id.clone(),
                                    path: source.transcript.clone(),
                                    dev: source.file[0],
                                    ino: source.file[1],
                                };
                                SourceCapture::reopen(witness, release.through, &release.digest)
                                    .map_err(|error| error.to_string())?;
                                predecessor
                                    .lock()
                                    .await
                                    .check_source_release(&old_key, &release)
                                    .map_err(|error| format!("{error:?}"))?;
                                root.pin_source_address(
                                    &key,
                                    binding.file[0],
                                    &old.binding,
                                    old.serial,
                                )
                                .map_err(|error| format!("{error:?}"))?;
                                owner
                                    .lock()
                                    .await
                                    .stage_source_grant(
                                        &attempt,
                                        SourceGrant {
                                            source: source.clone(),
                                            release: release.clone(),
                                        },
                                    )
                                    .await
                                    .map_err(|error| format!("{error:?}"))?;
                                predecessor
                                    .lock()
                                    .await
                                    .release_source(old_key, release.clone())
                                    .await
                                    .map_err(|error| format!("{error:?}"))?;
                                return owner
                                    .lock()
                                    .await
                                    .bind_exact_source(
                                        &attempt,
                                        source,
                                        ordinal,
                                        binding.start,
                                        Some((binding, Some(release))),
                                    )
                                    .await
                                    .map_err(|error| format!("{error:?}"));
                            }
                        }
                        if first {
                            root.pin_source_address(&key, binding.file[0], &binding, 1)
                                .map_err(|error| format!("{error:?}"))?;
                        }
                        owner
                            .lock()
                            .await
                            .bind_exact_source(
                                &attempt,
                                source,
                                ordinal,
                                binding.start,
                                Some((binding, None)),
                            )
                            .await
                            .map_err(|error| format!("{error:?}"))
                    })
                },
            )
        })
        .await
        .map_err(|error| error.to_string())?
    }

    pub(in crate::services::discord) async fn recover_source_grants(
        &self,
        channel: u64,
        owner: &ChannelOwner,
    ) -> Result<(), String> {
        let staged = owner.lock().await.staged_source_grants();
        for (attempt, grant) in staged {
            self.bind_source(channel, &attempt, grant.source, grant.release.to.ordinal)
                .await?;
        }
        Ok(())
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
        let candidates = owner.lock().await.source_bindings(nonce);
        for (id, binding) in candidates
            .into_iter()
            .filter(|(_, binding)| binding.logical == logical)
        {
            let path = std::path::PathBuf::from(&id.path);
            let source = crate::services::tui_o::shadow::SourceId {
                session_id: binding.session.clone(),
                path,
                dev: binding.file[0],
                ino: id.ino,
            };
            let seal = tokio::task::spawn_blocking(move || {
                let through = std::fs::metadata(&source.path)?.len();
                let capture = SourceCapture::open(source, through)?;
                let digest = capture.prefix_hash();
                capture.verify_eof(through, &digest)?;
                Ok::<_, std::io::Error>(SourceSeal {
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
    pub async fn bind_source_for_tests(
        &self,
        channel: u64,
        attempt: &AttemptId,
        source: crate::domain::human_input::native_source::Source,
        ordinal: u64,
    ) -> Result<(), String> {
        self.bind_source(channel, attempt, source, ordinal).await
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn recover_source_grants_for_tests(
        &self,
        channel: u64,
        owner: &ChannelOwner,
    ) -> Result<(), String> {
        self.recover_source_grants(channel, owner).await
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
