use std::sync::Arc;

use crate::domain::ids::ChannelId;

use super::HealthRegistry;
use super::runtime_resolve::{find_channel_bots, live_parent_id};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedLookup, HostedRecord, HostedState, external,
};
use crate::domain::human_input::HumanInputError;
use crate::domain::provider::ProviderKind;
use crate::services::chat::SharedData;
use crate::services::chat::session_runtime::{self, synthetic_thread_channel_name};
use crate::services::chat::settings::bot_settings_allow_channel;
use crate::services::session_host;
use crate::services::turn_host::{self, TurnHost};

const START_READY_CAP: std::time::Duration = std::time::Duration::from_secs(5);

pub(super) enum ThreadHost {
    Live { channel_name: String },
    Cold { channel_name: String },
}

pub struct ThreadTurnRuntime {
    pub(super) shared: Arc<SharedData>,
    takes_input: bool,
    parent: ChannelId,
    pub private: bool,
    pub archived_or_locked: bool,
    pub(super) start_name: Option<String>,
    pub(super) channel: ChannelId,
    defer_owner: bool,
}

impl ThreadTurnRuntime {
    pub fn parent_id(&self) -> u64 {
        self.parent.get()
    }

    pub async fn active_turn_id(&self) -> Option<String> {
        live_parent_id(&self.shared, self.channel).await.ok()?
    }

    pub async fn read(
        registry: &HealthRegistry,
        parent: ChannelId,
        provider: &ProviderKind,
        channel: ChannelId,
    ) -> Result<(Option<u64>, Self), String> {
        let candidates = registry.all_shared_for_provider(provider).await;
        let bots = find_channel_bots(&candidates, channel, Some(parent), provider).await?;
        let takes_input = bots.new_input.is_some();
        let (shared, _) = bots.for_existing()?;
        if shared.provider != *provider {
            return Err("Discord runtime provider differs from the binding".into());
        }
        use crate::services::chat::shared_state::channel::ReadMode;
        use crate::services::session_host::surface_policy::VerifiedSurface;
        let io = shared.turn_io(channel).ok_or("no http")?;
        let read = match (io.read)(channel, ReadMode::Direct).await {
            Ok(read) => read.checked(channel)?,
            Err(error) if error.missing => None,
            Err(error) => return Err(error.detail),
        };
        let private = read.as_ref().is_some_and(|info| info.private);
        let mut archived_or_locked = false;
        let observed = match read {
            Some(info) if info.id == channel => {
                let parent_read = VerifiedSurface::checked_parent(&info);
                if parent_read == Some(parent.get()) {
                    archived_or_locked = info.closed;
                    crate::services::tui_o::cutover::record_discord_channel_read(
                        channel.get(),
                        Ok(Some(info)),
                    )?;
                }
                parent_read
            }
            None => None,
            Some(_) => return Err("Discord returned a different channel".to_owned()),
        };
        Ok((
            observed,
            Self {
                shared,
                takes_input,
                parent,
                private,
                archived_or_locked,
                start_name: None,
                channel,
                defer_owner: false,
            },
        ))
    }

    pub async fn startable(
        registry: &HealthRegistry,
        parent: ChannelId,
        provider: &ProviderKind,
        channel: ChannelId,
    ) -> Result<Self, String> {
        Self::startable_with(registry, parent, provider, channel, false).await
    }

    pub(super) async fn startable_with(
        registry: &HealthRegistry,
        parent: ChannelId,
        provider: &ProviderKind,
        channel: ChannelId,
        defer_owner: bool,
    ) -> Result<Self, String> {
        let prepare = async {
            let (observed, mut thread) = Self::read(registry, parent, provider, channel).await?;
            thread.defer_owner = defer_owner;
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

    pub fn parent_consistent(&self) -> bool {
        let policy = crate::services::tui_o::cutover::writer_policy_channel(self.channel.get());
        policy == self.channel.get() || policy == self.parent.get()
    }

    pub async fn author_allowed(&self, author_id: u64) -> Result<(), HumanInputError> {
        super::turn_deliver::authorize_on_shared(&self.shared, author_id).await
    }

    pub(super) fn input_runtime(&self) -> Result<Arc<SharedData>, String> {
        let accepted = self.takes_input.then(|| self.shared.clone());
        accepted.ok_or_else(|| "channel_bot_not_selected".to_owned())
    }

    pub async fn start_allowed(&mut self) -> Result<bool, ()> {
        if !self.takes_input
            || crate::config::remote_agents::blocks_local(
                self.channel.get(),
                Some(self.parent.get()),
            )
        {
            return Ok(false);
        }
        let parent = self
            .shared
            .channel(self.parent)
            .await
            .map_err(|_| ())?
            .ok_or(())?;
        if parent.id != self.parent {
            return Err(());
        }
        let settings = self.shared.settings.read().await;
        if settings.provider != self.shared.provider
            || !bot_settings_allow_channel(&settings, self.parent)
            || !super::super::agentdesk_config::thread_inheritance_enabled(
                self.parent,
                Some(&parent.name),
            )
        {
            return Ok(false);
        }
        self.start_name = Some(synthetic_thread_channel_name(&parent.name, self.channel));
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

    pub async fn wait_start_ready(&self) -> Result<(), &'static str> {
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

    pub async fn check_ready(&self) -> Result<(), &'static str> {
        let shared = &self.shared;
        let channel = self.channel.get();
        if !shared.live_input_ready(self.channel) {
            return Err("thread_boot_unverified");
        }
        if shared.turn_io(self.channel).is_none() || shared.http.cached_bot_token.get().is_none() {
            return Err("thread_runtime_unavailable");
        }
        if !self.parent_consistent() {
            return Err("thread_parent_conflict");
        }
        use crate::services::tui_o::cutover::intake_route;
        let provider = shared.provider.as_str();
        let route = intake_route::route(provider, channel);
        if matches!(route, intake_route::IntakeRoute::Hold(_))
            && !(self.defer_owner
                && intake_route::unclaimed_foreign_thread(provider, channel, self.parent.get()))
            && !(self.start_name.is_some()
                && intake_route::local_writer_pending(provider, channel, &route)
                && matches!(
                    session_host::thread_host::parent_policy_for(channel, provider),
                    session_host::thread_host::PolicyHost::Hosted { .. }
                ))
        {
            return Err("thread_output_unready");
        }
        let pool = shared.pg_pool.as_ref().ok_or("thread_owner_unverified")?;
        self.check_owner(pool).await
    }

    pub(super) async fn host(&self) -> Result<ThreadHost, &'static str> {
        use super::super::host_key_derivation::derive_hosted_lookup;
        self.check_ready().await?;
        let shared = &self.shared;
        let channel = self.channel.get();
        let pool = shared.pg_pool.as_ref().ok_or("thread_owner_unverified")?;
        let known = {
            let core = shared.core.lock().await;
            core.sessions
                .get(&self.channel)
                .map(|session| (session.channel_name.clone(), session.current_path.clone()))
        };
        let (channel_name, _path, _parent_name) = match known {
            Some((name, path)) => (name.ok_or("thread_boot_unverified")?, path, None),
            None => {
                let io = shared
                    .turn_io(self.channel)
                    .ok_or("thread_runtime_unavailable")?;
                let parent = session_runtime::resolve_thread_parent_and_record(&io, self.channel)
                    .await
                    .filter(|(parent, _)| *parent == self.parent)
                    .ok_or("thread_parent_conflict")?;
                let name = parent.1.ok_or("thread_parent_unnamed")?;
                (
                    synthetic_thread_channel_name(&name, self.channel),
                    None,
                    Some(name),
                )
            }
        };
        let provider = &shared.provider;
        let hash = &shared.token_hash;
        let logical = provider.build_tmux_session_name(&channel_name);
        let hashes = std::slice::from_ref(hash);
        let lookup = derive_hosted_lookup(pool, hashes, provider, channel, &logical).await;
        let record = match lookup {
            HostedLookup::Found(row) => row.record,
            HostedLookup::Missing => HostedRecord::Legacy,
            _ => return Err("thread_host_unverified"),
        };
        if *provider != ProviderKind::Antigravity && session_host::surface_policy::relayed(channel)
        {
            return Ok(match record {
                HostedRecord::Known(row) if row.state == HostedState::Bound => {
                    match session_host::registry::execution_ended(&row).await {
                        Ok(Some(true)) => ThreadHost::Cold { channel_name },
                        Ok(Some(false)) => ThreadHost::Live { channel_name },
                        _ => return Err("thread_execution_unverified"),
                    }
                }
                _ => ThreadHost::Cold { channel_name },
            });
        }
        let key = super::super::session_locator::current_row(pool, hash, provider, channel)
            .await
            .map_err(|_| "thread_host_unverified")?
            .map(|(_, key)| key)
            .unwrap_or_else(|| {
                super::super::adk_session::build_namespaced_session_key(hash, provider, &logical)
            });
        let host = turn_host::for_turn(Some(pool), provider, channel, Some(&key)).await;
        match (record, host) {
            (_, TurnHost::Refused(reason))
                if cfg!(windows) && *provider == ProviderKind::Antigravity =>
            {
                Err(reason.reason_code())
            }
            #[cfg(unix)]
            (record, TurnHost::Hosted(plan))
                if !plan.bootstrap
                    && plan.child_fresh(channel, provider)
                    && plan
                        .row
                        .as_ref()
                        .map_or(record == HostedRecord::Legacy, |row| row.record == record) =>
            {
                Ok(ThreadHost::Cold { channel_name })
            }
            #[cfg(unix)]
            (HostedRecord::Known(row), TurnHost::Hosted(plan)) => {
                use session_host::registry;
                let local = crate::config::session_hosts::local_node();
                let root = crate::config::runtime_root();
                let ours = row.state == HostedState::Bound
                    && row.owner.logical_key == logical
                    && row.owner.channel_id == channel.to_string()
                    && row.owner.discord_token_hash == *hash
                    && row.owner.provider == provider.as_str()
                    && root.as_deref() == Some(std::path::Path::new(&row.owner.runtime_root))
                    && local.as_deref() == Some(row.owner.owner_node.as_str())
                    && local.as_deref() == Some(plan.endpoint.execution_node.as_str())
                    && plan.places(&row);
                let switched_on = plan.switched_on(provider);
                let same = !plan.bootstrap
                    && plan.row.is_some_and(|observed| {
                        observed.record == HostedRecord::Known(row.clone())
                    });
                let verified = ours && same && switched_on;
                if !verified {
                    return Err("thread_execution_unverified");
                }
                if row.direct {
                    return match registry::execution_ended(&row).await {
                        Ok(Some(true)) => Ok(ThreadHost::Cold { channel_name }),
                        Ok(Some(false)) => Ok(ThreadHost::Live { channel_name }),
                        _ => Err("thread_execution_unverified"),
                    };
                }
                let live = tokio::task::spawn_blocking(move || registry::working_dir(&row))
                    .await
                    .ok()
                    .flatten()
                    .ok_or("thread_execution_unverified")?;
                let path = match _path {
                    Some(path) => path,
                    None => self.restore_workspace(&channel_name, _parent_name).await?,
                };
                let expected = std::fs::canonicalize(path).map_err(|_| "thread_boot_unverified")?;
                if !expected.is_dir() || live.canonicalize().ok() != Some(expected) {
                    return Err("thread_boot_unverified");
                }
                Ok(ThreadHost::Live { channel_name })
            }
            _ => Err("thread_execution_unverified"),
        }
    }

    #[cfg(unix)]
    async fn restore_workspace(
        &self,
        channel_name: &str,
        parent_name: Option<String>,
    ) -> Result<String, &'static str> {
        use super::super::input::start::provider_isolation::resolve_thread_workspace;
        let shared = &self.shared;
        let io = shared
            .turn_io(self.channel)
            .ok_or("thread_runtime_unavailable")?;
        session_runtime::auto_restore_session(shared, self.channel, &io).await;
        let core = shared.core.lock().await;
        if let Some(session) = core.sessions.get(&self.channel) {
            return session
                .current_path
                .clone()
                .filter(|_| session.channel_name.as_deref() == Some(channel_name))
                .ok_or("thread_boot_unverified");
        }
        drop(core);
        let parent = (self.parent, parent_name);
        resolve_thread_workspace(self.channel, Some(channel_name), Some(&parent))
            .ok_or("thread_boot_unverified")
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
