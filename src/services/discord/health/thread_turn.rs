use std::sync::{Arc, atomic::Ordering};

use poise::serenity_prelude::ChannelId;

use super::HealthRegistry;
use super::runtime_resolve::{live_parent_id, resolve_direct_channel_runtime};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedLookup, HostedRecord, HostedState, external,
};
use crate::domain::human_input::HumanInputError;
use crate::domain::provider::ProviderKind;
use crate::services::discord::SharedData;
use crate::services::discord::session_runtime::timed_channel_read;
use crate::services::session_host;

const START_READY_CAP: std::time::Duration = std::time::Duration::from_secs(5);

pub(super) enum ThreadHost {
    Live,
    Cold { channel_name: String },
}

pub(crate) struct ThreadTurnRuntime {
    pub(super) shared: Arc<SharedData>,
    parent: ChannelId,
    pub(crate) private: bool,
    pub(crate) archived_or_locked: bool,
    pub(super) start_name: Option<String>,
    pub(super) channel: ChannelId,
}

impl ThreadTurnRuntime {
    pub(crate) fn parent_id(&self) -> u64 {
        self.parent.get()
    }

    pub(crate) async fn active_turn_id(&self) -> Option<String> {
        live_parent_id(&self.shared, self.channel).await.ok()?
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
        use adk_discord::services::discord::id_bridge::{channel_info, checked_read};
        use poise::serenity_prelude::Channel;
        let read = timed_channel_read(&http, channel, "turn_http_thread")
            .await
            .map_err(|error| error.to_string())?;
        let mut archived_or_locked = false;
        let observed = match &read {
            Channel::Guild(guild) if guild.id == channel => {
                let parent_read = VerifiedSurface::checked_parent(&channel_info(guild));
                if parent_read == Some(parent.get()) {
                    archived_or_locked = guild
                        .thread_metadata
                        .as_ref()
                        .is_some_and(|info| info.archived || info.locked);
                    crate::services::tui_o::cutover::record_discord_channel_read(
                        channel.get(),
                        checked_read(channel, Ok(&read)),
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
                private: matches!(&read, Channel::Guild(guild) if guild.kind == poise::serenity_prelude::ChannelType::PrivateThread),
                archived_or_locked,
                start_name: None,
                channel,
            },
        ))
    }

    pub(crate) async fn startable(
        registry: &HealthRegistry,
        parent: ChannelId,
        provider: &ProviderKind,
        channel: ChannelId,
    ) -> Result<Self, String> {
        let prepare = async {
            let (observed, mut thread) = Self::read(registry, parent, provider, channel).await?;
            if observed != Some(parent.get()) || thread.archived_or_locked {
                return Err("thread_parent_unverified".to_owned());
            }
            if thread.start_allowed().await != Ok(true) {
                return Err("thread_start_not_permitted".to_owned());
            }
            thread.wait_start_ready().await?;
            Ok(thread)
        };
        tokio::time::timeout(START_READY_CAP, prepare)
            .await
            .map_err(|_| "thread_readiness_timed_out".to_owned())?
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

    pub(crate) async fn start_allowed(&mut self) -> Result<bool, ()> {
        use crate::services::discord::settings::validate_bot_channel_routing;
        use poise::serenity_prelude::Channel;
        if crate::config::remote_agents::blocks_local(self.channel.get(), Some(self.parent.get())) {
            return Ok(false);
        }
        let http = self.shared.serenity_http_or_token_fallback().ok_or(())?;
        let Channel::Guild(parent) = timed_channel_read(&http, self.parent, "turn_http_parent")
            .await
            .map_err(|_| ())?
        else {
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

    pub(super) async fn claim_input(&self) -> Result<(), String> {
        let id = self.channel.to_string();
        if let Some(pool) = &self.shared.pg_pool {
            let read = external::detached(pool, &id).await;
            if read.map_err(|error| error.to_string())? {
                return Err("external_session_unbound".into());
            }
        }
        crate::services::tui_o::cutover::claimed_child_input(self.channel.get())
    }

    pub(crate) async fn wait_start_ready(&self) -> Result<(), &'static str> {
        self.claim_input().await.map_err(|error| {
            tracing::warn!(channel_id = self.channel.get(), %error, "thread start input held");
            "thread_output_unready"
        })?;
        let ready = self.check_ready().await;
        #[cfg(unix)]
        if ready == Err("thread_output_unready") {
            crate::services::tui_o::cutover::intake_route::wait_initial_child_writer(
                self.shared.provider.as_str(),
                self.channel.get(),
            )
            .await;
            return self.check_ready().await;
        }
        ready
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
        use crate::services::tui_o::cutover::intake_route;
        let provider = shared.provider.as_str();
        let route = intake_route::route(provider, channel);
        if matches!(route, intake_route::IntakeRoute::Hold(_))
            && !(self.start_name.is_some()
                && intake_route::local_writer_pending(provider, channel, &route)
                && matches!(
                    session_host::thread_host::parent_policy(channel),
                    session_host::thread_host::PolicyHost::Hosted { .. }
                ))
        {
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
        if shared.provider != ProviderKind::Antigravity
            && crate::services::session_host::surface_policy::relayed(channel)
        {
            return Ok(match record {
                HostedRecord::Known(row) if row.state == HostedState::Bound => ThreadHost::Live,
                _ => ThreadHost::Cold { channel_name },
            });
        }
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
            (_, crate::services::turn_host::TurnHost::Refused(reason))
                if cfg!(windows) && shared.provider == ProviderKind::Antigravity =>
            {
                return Err(reason.reason_code());
            }
            #[cfg(unix)]
            (record, crate::services::turn_host::TurnHost::Hosted(plan))
                if !plan.bootstrap
                    && plan.child_fresh(channel)
                    && plan
                        .row
                        .as_ref()
                        .map_or(record == HostedRecord::Legacy, |row| row.record == record) =>
            {
                return Ok(ThreadHost::Cold { channel_name });
            }
            #[cfg(unix)]
            (HostedRecord::Known(row), crate::services::turn_host::TurnHost::Hosted(plan)) => {
                let local = crate::config::session_hosts::local_node();
                let root = crate::config::runtime_root();
                let ours = row.state == HostedState::Bound
                    && row.owner.logical_key == logical
                    && row.owner.channel_id == channel.to_string()
                    && row.owner.discord_token_hash == shared.token_hash
                    && row.owner.provider == shared.provider.as_str()
                    && root.as_deref() == Some(std::path::Path::new(&row.owner.runtime_root))
                    && local.as_deref() == Some(row.owner.owner_node.as_str())
                    && local.as_deref() == Some(plan.endpoint.execution_node.as_str())
                    && plan.places(&row);
                let switched_on = plan.switched_on(&shared.provider);
                let same = session_id.is_some()
                    && !plan.bootstrap
                    && plan.row.is_some_and(|observed| {
                        observed.record == HostedRecord::Known(row.clone())
                    });
                if !ours || !same || !switched_on {
                    return Err("thread_execution_unverified");
                }
                session_host::registry::execution_alive(&row)
                    .await
                    .then_some(ThreadHost::Live)
            }
            _ => None,
        };
        live.ok_or("thread_execution_unverified")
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
