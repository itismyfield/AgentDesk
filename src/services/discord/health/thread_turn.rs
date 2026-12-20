use std::sync::{Arc, atomic::Ordering};

use poise::serenity_prelude::ChannelId;

use super::HealthRegistry;
use super::runtime_resolve::resolve_direct_channel_runtime;
use crate::db::dispatched_sessions::hosted_execution::{HostedLookup, HostedRecord, HostedState};
use crate::domain::human_input::HumanInputError;
use crate::services::discord::SharedData;
use crate::services::provider::ProviderKind;
use crate::services::session_host::{self, HostKind, HostLiveness};

pub(super) enum ThreadHost {
    Live(HostKind),
    Cold { channel_name: String },
}

pub(crate) struct ThreadTurnRuntime {
    pub(super) shared: Arc<SharedData>,
    parent: ChannelId,
    pub(crate) archived_or_locked: bool,
    pub(super) start_name: Option<String>,
    pub(super) channel: ChannelId,
}

impl ThreadTurnRuntime {
    pub(crate) fn parent_id(&self) -> u64 {
        self.parent.get()
    }

    pub(crate) async fn read(
        registry: &HealthRegistry,
        parent: ChannelId,
        provider: &ProviderKind,
        channel: ChannelId,
    ) -> Result<(Option<u64>, Self), String> {
        let (http, shared) = resolve_direct_channel_runtime(registry, parent, provider).await?;
        if shared.provider != *provider {
            return Err("Discord runtime provider differs from the binding".into());
        }
        use crate::services::session_host::surface_policy::VerifiedSurface;
        use poise::serenity_prelude::Channel;
        let read = channel
            .to_channel(&http)
            .await
            .map_err(|error| error.to_string())?;
        let mut archived_or_locked = false;
        let observed = match &read {
            Channel::Guild(guild) if guild.id == channel => {
                let parent_read = VerifiedSurface::checked_parent(guild);
                if parent_read == Some(parent.get()) {
                    archived_or_locked = guild
                        .thread_metadata
                        .as_ref()
                        .is_some_and(|info| info.archived || info.locked);
                    crate::services::tui_o::cutover::record_discord_channel_read(
                        channel.get(),
                        Ok(&read),
                    )?;
                }
                parent_read
            }
            other if other.id() == channel => None,
            _ => return Err("Discord returned a different channel".to_owned()),
        };
        Ok((
            observed,
            Self {
                shared,
                parent,
                archived_or_locked,
                start_name: None,
                channel,
            },
        ))
    }

    pub(in crate::services::discord) async fn prepare_worker_parent(
        registry: &HealthRegistry,
        parent: ChannelId,
        provider: &ProviderKind,
    ) -> Result<WorkerParent, String> {
        use poise::serenity_prelude::{Channel, ChannelType};

        let (http, shared) = resolve_direct_channel_runtime(registry, parent, provider).await?;
        let restart = &shared.restart;
        if shared.provider != *provider
            || shared.http.cached_serenity_ctx.get().is_none()
            || shared.http.cached_bot_token.get().is_none()
            || !restart.reconcile_done.load(Ordering::Acquire)
            || restart.restart_pending.load(Ordering::Acquire)
        {
            return Err("thread_worker_runtime_unavailable".into());
        }
        let observed = parent
            .to_channel(&http)
            .await
            .map_err(|error| error.to_string())?;
        if !matches!(observed, Channel::Guild(channel) if channel.id == parent && channel.kind == ChannelType::Text)
        {
            return Err("thread_worker_parent_unverified".into());
        }
        Ok(WorkerParent {
            http,
            shared,
            parent,
        })
    }

    pub(in crate::services::discord) fn child_id(&self) -> ChannelId {
        self.channel
    }

    pub(super) fn scope_metadata(&self, metadata: Option<serde_json::Value>) -> serde_json::Value {
        let parent = serde_json::Value::String(self.parent.to_string());
        match metadata {
            Some(serde_json::Value::Object(mut object)) => {
                object.insert("parent_channel_id".to_owned(), parent);
                serde_json::Value::Object(object)
            }
            Some(value) => {
                serde_json::json!({"trigger_metadata": value, "parent_channel_id": parent})
            }
            None => serde_json::json!({"parent_channel_id": parent}),
        }
    }

    pub(crate) fn parent_consistent(&self) -> bool {
        let policy = crate::services::tui_o::cutover::writer_policy_channel(self.channel.get());
        policy == self.channel.get() || policy == self.parent.get()
    }

    pub(crate) async fn author_allowed(&self, author_id: u64) -> Result<(), HumanInputError> {
        super::turn_deliver::authorize_on_shared(&self.shared, author_id).await
    }

    /// Reads the child's current execution before the routes can reserve an original.
    pub(crate) async fn check_live(&self) -> Result<HostKind, &'static str> {
        match self.host().await? {
            ThreadHost::Live(kind) => Ok(kind),
            ThreadHost::Cold { .. } => Err("thread_cold"),
        }
    }

    pub(crate) async fn start_allowed(&mut self) -> Result<bool, ()> {
        use crate::services::discord::settings::validate_bot_channel_routing;
        use poise::serenity_prelude::Channel;
        if crate::config::remote_agents::blocks_local(self.channel.get(), Some(self.parent.get())) {
            return Ok(false);
        }
        let http = self.shared.serenity_http_or_token_fallback().ok_or(())?;
        let Channel::Guild(parent) = self.parent.to_channel(&http).await.map_err(|_| ())? else {
            return Err(());
        };
        if parent.id != self.parent {
            return Err(());
        }
        let settings = self.shared.settings.read().await;
        if settings.provider != self.shared.provider
            || !super::super::agentdesk_config::thread_inheritance_enabled(
                self.parent,
                Some(&parent.name),
            )
            || validate_bot_channel_routing(
                &settings,
                &self.shared.provider,
                self.parent,
                Some(&parent.name),
                false,
            )
            .is_err()
        {
            return Ok(false);
        }
        self.start_name = Some(
            super::super::session_runtime::synthetic_thread_channel_name(
                &parent.name,
                self.channel,
            ),
        );
        Ok(true)
    }

    pub(crate) async fn check_ready(&self) -> Result<(), &'static str> {
        let shared = &self.shared;
        let channel = self.channel.get();
        let restart = &shared.restart;
        if !restart.reconcile_done.load(Ordering::Acquire)
            || restart.restart_pending.load(Ordering::Acquire)
        {
            return Err("thread_boot_unverified");
        }
        if shared.http.cached_serenity_ctx.get().is_none()
            || shared.http.cached_bot_token.get().is_none()
        {
            return Err("thread_runtime_unavailable");
        }
        if !self.parent_consistent() {
            return Err("thread_parent_conflict");
        }
        if matches!(
            crate::services::tui_o::cutover::intake_route::route(shared.provider.as_str(), channel),
            crate::services::tui_o::cutover::intake_route::IntakeRoute::Hold(_)
        ) {
            return Err("thread_output_unready");
        }
        let pool = shared.pg_pool.as_ref().ok_or("thread_owner_unverified")?;
        self.check_owner(pool).await
    }

    pub(super) async fn host(&self) -> Result<ThreadHost, &'static str> {
        self.check_ready().await?;
        let shared = &self.shared;
        let channel = self.channel.get();
        let pool = shared.pg_pool.as_ref().ok_or("thread_owner_unverified")?;
        let known = {
            let core = shared.core.lock().await;
            core.sessions.get(&self.channel).map(|session| {
                let id = session.session_id.clone().filter(|id| !id.is_empty());
                (session.channel_name.clone(), id)
            })
        };
        let (channel_name, session_id) = match known {
            Some((name, session_id)) => (name.ok_or("thread_boot_unverified")?, session_id),
            None => (self.unstarted_name().await?, None),
        };
        let logical = shared.provider.build_tmux_session_name(&channel_name);
        let lookup = super::super::host_key_derivation::derive_hosted_lookup(
            pool,
            std::slice::from_ref(&shared.token_hash),
            &shared.provider,
            channel,
            &logical,
        )
        .await;
        let record = match lookup {
            HostedLookup::Found(row) => row.record,
            HostedLookup::Missing => HostedRecord::Legacy,
            _ => return Err("thread_host_unverified"),
        };
        let key = super::super::session_locator::current_row(
            pool,
            &shared.token_hash,
            &shared.provider,
            channel,
        )
        .await
        .map_err(|_| "thread_host_unverified")?
        .map(|(_, key)| key)
        .unwrap_or_else(|| {
            super::super::adk_session::build_namespaced_session_key(
                &shared.token_hash,
                &shared.provider,
                &logical,
            )
        });
        let host =
            crate::services::turn_host::for_turn(Some(pool), &shared.provider, channel, Some(&key))
                .await;
        let live = match (record, host) {
            #[cfg(unix)]
            (HostedRecord::Known(row), crate::services::turn_host::TurnHost::Herdr(plan)) => {
                let local = crate::config::session_hosts::local_node();
                let root = crate::config::runtime_root();
                let ours = row.state == HostedState::Bound
                    && row.owner.logical_key == logical
                    && row.owner.channel_id == channel.to_string()
                    && row.owner.discord_token_hash == shared.token_hash
                    && row.owner.provider == shared.provider.as_str()
                    && root.as_deref() == Some(std::path::Path::new(&row.owner.runtime_root))
                    && local.as_deref() == Some(row.owner.owner_node.as_str())
                    && row.location.as_ref().is_some_and(|at| {
                        local.as_deref() == Some(at.execution_node.as_str())
                            && at.endpoint_config_key == plan.endpoint.config_key
                            && at.socket_addr == plan.endpoint.socket_addr
                            && at.named_session == plan.endpoint.herdr_session
                    });
                let same = session_id.is_some()
                    && !plan.bootstrap
                    && plan.row.is_some_and(|observed| {
                        observed.record == HostedRecord::Known(row.clone())
                    });
                if !ours
                    || !same
                    || !crate::services::turn_host::herdr_turn_switched_on_for(&shared.provider)
                {
                    return Err("thread_execution_unverified");
                }
                let target = session_host::herdr_endpoints().target(&row);
                tokio::task::spawn_blocking(move || {
                    target.is_some_and(|target| target.execution_alive())
                })
                .await
                .unwrap_or(false)
                .then_some(HostKind::Herdr)
            }
            (record, crate::services::turn_host::TurnHost::Tmux)
                if matches!(&record, HostedRecord::Legacy)
                    || matches!(&record, HostedRecord::Known(row)
                        if row.state == HostedState::Retired) =>
            {
                match tmux_liveness(&logical).await {
                    HostLiveness::DeadOrAbsent => return Ok(ThreadHost::Cold { channel_name }),
                    HostLiveness::ProbeError => None,
                    HostLiveness::Live => maps_to_child(channel, &logical, session_id.as_deref())
                        .then_some(HostKind::Tmux),
                }
            }
            _ => None,
        };
        live.map(ThreadHost::Live)
            .ok_or("thread_execution_unverified")
    }

    async fn unstarted_name(&self) -> Result<String, &'static str> {
        use crate::services::discord::session_runtime::{
            resolve_thread_parent_and_record, synthetic_thread_channel_name,
        };
        let ctx = self.shared.http.cached_serenity_ctx.get();
        let http = &ctx.ok_or("thread_runtime_unavailable")?.http;
        let (_, parent_name) = resolve_thread_parent_and_record(http, self.channel)
            .await
            .filter(|(parent, _)| *parent == self.parent)
            .ok_or("thread_parent_conflict")?;
        let parent_name = parent_name.ok_or("thread_parent_unnamed")?;
        Ok(synthetic_thread_channel_name(&parent_name, self.channel))
    }

    pub(super) async fn check_owner(&self, pool: &sqlx::PgPool) -> Result<(), &'static str> {
        use crate::services::cluster::intake_router_hook::owner_record::{
            OwnerIdentity, read_latest_owner_in_tx,
        };
        let identity = OwnerIdentity::new(self.shared.provider.as_str(), &self.channel.to_string());
        let mut tx = pool.begin().await.map_err(|_| "thread_owner_unverified")?;
        let owner = read_latest_owner_in_tx(&mut tx, &identity)
            .await
            .map_err(|_| "thread_owner_unverified")?;
        tx.rollback().await.map_err(|_| "thread_owner_unverified")?;
        if let Some(owner) = owner
            && (owner.status != "active"
                || crate::config::session_hosts::local_node().as_deref()
                    != Some(owner.owner_instance_id.as_str()))
        {
            return Err("thread_owner_unavailable");
        }
        Ok(())
    }
}

pub(in crate::services::discord) struct WorkerParent {
    http: Arc<poise::serenity_prelude::Http>,
    shared: Arc<SharedData>,
    parent: ChannelId,
}

impl WorkerParent {
    pub(in crate::services::discord) async fn open(self) -> Result<ThreadTurnRuntime, String> {
        use crate::services::session_host::surface_policy::VerifiedSurface;
        use poise::serenity_prelude::{AutoArchiveDuration, ChannelType, CreateThread};
        let Self {
            http,
            shared,
            parent,
        } = self;
        let child = parent
            .create_thread(
                &*http,
                CreateThread::new("위임 작업")
                    .kind(ChannelType::PublicThread)
                    .auto_archive_duration(AutoArchiveDuration::OneDay),
            )
            .await
            .map_err(|error| error.to_string())?;
        if child.id == parent
            || child.id.get() == 0
            || child.kind != ChannelType::PublicThread
            || VerifiedSurface::checked_parent(&child) != Some(parent.get())
        {
            return Err("thread_worker_child_unverified".into());
        }
        crate::services::tui_o::cutover::record_thread_child(&child, true);
        let runtime = ThreadTurnRuntime {
            shared,
            parent,
            channel: child.id,
            archived_or_locked: child
                .thread_metadata
                .as_ref()
                .is_some_and(|info| info.archived || info.locked),
            start_name: None,
        };
        if !runtime.parent_consistent() {
            return Err("thread_worker_parent_conflict".into());
        }
        Ok(runtime)
    }
}

fn maps_to_child(channel: u64, logical: &str, session_id: Option<&str>) -> bool {
    use crate::services::tui_prompt_dedupe::{
        owner_channel_for_tmux_session, peek_tmux_runtime_binding,
    };
    owner_channel_for_tmux_session(logical) == Some(channel)
        && peek_tmux_runtime_binding(logical)
            .and_then(|binding| binding.session_id)
            .is_some_and(|bound| session_id.map_or(!bound.is_empty(), |known| known == bound))
}

async fn tmux_liveness(logical: &str) -> HostLiveness {
    let logical = logical.to_owned();
    tokio::task::spawn_blocking(move || {
        use crate::services::session_host::{HostSessionRef, TmuxHost};
        let at = HostSessionRef::tmux(&logical);
        let live = TmuxHost.liveness_within(at, std::time::Duration::from_secs(2));
        let marker = session_host::read_host_kind_marker(&logical);
        if live == HostLiveness::Live && !session_host::operation_policy::marker_is_tmux(&marker) {
            return HostLiveness::ProbeError;
        }
        live
    })
    .await
    .unwrap_or(HostLiveness::ProbeError)
}
