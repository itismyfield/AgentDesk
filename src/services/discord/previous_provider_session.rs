use crate::services::session_host::{current_tmux_owner_marker, with_tmux_source_authority};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use poise::serenity_prelude::ChannelId;

use super::{SharedData, session_locator};
use crate::db::dispatched_sessions::{ProviderSessionIds, load_provider_session_ids_pg};
use crate::db::session_transcripts::PreviousProviderSession;
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::tui_prompt_dedupe::{binding_context, hosted_source};
use adk_engine::services::session_selector_validity::selected_provider_session;

#[derive(Default)]
pub(super) struct Selection<'a> {
    pub(super) key: Option<&'a str>,
    pub(super) session_id: Option<&'a str>,
    pub(super) cwd: Option<&'a Path>,
    pub(super) logical: Option<&'a str>,
}

pub(super) async fn for_channel(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    selection: Selection<'_>,
) -> Result<Option<PreviousProviderSession>, String> {
    let Some(pool) = shared.pg_pool.as_ref() else {
        return Ok(None);
    };
    let (memory_id, memory_cwd, memory_logical) = {
        let core = shared.core.lock().await;
        let session = core.sessions.get(&channel);
        (
            session.and_then(|session| session.session_id.clone()),
            session.and_then(|session| session.current_path.clone()),
            session
                .and_then(|session| session.channel_name.as_deref())
                .map(|name| provider.build_tmux_session_name(name)),
        )
    };
    let logical = selection.logical.or(memory_logical.as_deref());
    let key = match selection.key.and_then(nonempty) {
        Some(key) => Some(key.to_owned()),
        None => session_locator::current_row(pool, &shared.token_hash, provider, channel.get())
            .await?
            .map(|(_, key)| key)
            .or_else(|| {
                logical.map(|logical| {
                    super::adk_session::build_namespaced_session_key(
                        &shared.token_hash,
                        provider,
                        logical,
                    )
                })
            }),
    };
    let ids = match key.as_deref() {
        Some(key) => load_provider_session_ids_pg(pool, key, Some(provider.as_str())).await?,
        None => None,
    };
    let stored_logical = ids.as_ref().and_then(|ids| {
        super::session_identity::tmux_name_from_session_key(&ids.resolved_session_key)
    });
    capture(
        provider,
        channel,
        ids,
        Selection {
            key: None,
            logical: stored_logical.as_deref().or(logical),
            session_id: selection.session_id.or(memory_id.as_deref()),
            cwd: selection.cwd.or(memory_cwd.as_deref().map(Path::new)),
        },
        None,
    )
    .await
}

#[cfg(unix)]
pub(super) async fn for_hosted_execution(
    pool: &sqlx::PgPool,
    provider: &ProviderKind,
    channel: ChannelId,
    row: &crate::db::dispatched_sessions::hosted_execution::HostedObservation,
) -> Result<Option<PreviousProviderSession>, String> {
    use crate::db::dispatched_sessions::hosted_execution::HostedRecord;
    let HostedRecord::Known(execution) = &row.record else {
        return Ok(None);
    };
    let ids = row.provider_session_ids(pool).await?;
    capture(
        provider,
        channel,
        ids,
        Selection {
            logical: Some(&execution.owner.logical_key),
            ..Selection::default()
        },
        Some(&execution.execution_nonce),
    )
    .await
}

async fn capture(
    provider: &ProviderKind,
    channel: ChannelId,
    stored: Option<ProviderSessionIds>,
    selection: Selection<'_>,
    execution_nonce: Option<&str>,
) -> Result<Option<PreviousProviderSession>, String> {
    let provider = provider.clone();
    let logical = selection.logical.map(str::to_owned);
    let fallback_id = selection.session_id.and_then(nonempty).map(str::to_owned);
    let fallback_cwd = selection.cwd.map(Path::to_path_buf);
    let execution_nonce = execution_nonce.map(str::to_owned);
    tokio::task::spawn_blocking(move || {
        let context = logical.as_deref().and_then(|logical| {
            execution_context(&provider, channel, logical, execution_nonce.as_deref())
        });
        let root = context
            .as_ref()
            .and_then(|context| context.provider_root.as_deref());
        let id = stored
            .as_ref()
            .and_then(|ids| {
                selected_provider_session(Some(provider.as_str()), ids, root.and_then(Path::parent))
            })
            .or(fallback_id.as_deref())?;
        let cwd = stored
            .as_ref()
            .and_then(|ids| ids.cwd.as_deref().and_then(nonempty).map(Path::new))
            .or(fallback_cwd.as_deref());
        let path = context
            .as_ref()
            .and_then(|context| hosted_source::capture_session_in_context(context, id))
            .and_then(|binding| matching_transcript(&provider, id, &binding.source.path))
            .or_else(|| find_transcript(&provider, id, cwd, root));
        Some(PreviousProviderSession {
            provider: provider.as_str().to_owned(),
            session_id: id.to_owned(),
            path,
        })
    })
    .await
    .map_err(|error| error.to_string())
}

fn nonempty(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn execution_context(
    provider: &ProviderKind,
    channel: ChannelId,
    logical: &str,
    nonce: Option<&str>,
) -> Option<binding_context::BindingContext> {
    with_tmux_source_authority(logical, |_| {
        let observed;
        let nonce = match nonce {
            Some(nonce) => nonce,
            None => {
                let binding_context::SpawnNonceMarker::Known(nonce) =
                    binding_context::observe_spawn_nonce_marker(logical)
                else {
                    return None;
                };
                observed = nonce;
                &observed
            }
        };
        let context = binding_context::execution_context(provider.as_str(), nonce).ok()?;
        (context.channel_id == Some(channel.get())
            && context.tmux_session == logical
            && context.owner_runtime_root == current_tmux_owner_marker())
        .then_some(context)
    })
}

fn find_transcript(
    provider: &ProviderKind,
    id: &str,
    cwd: Option<&Path>,
    root: Option<&Path>,
) -> Option<PathBuf> {
    uuid::Uuid::parse_str(id).ok()?;
    let path = match provider {
        ProviderKind::Claude => {
            crate::services::claude_tui::transcript_tail::claude_transcript_path(
                cwd?,
                id,
                root.and_then(Path::parent),
            )
            .ok()?
        }
        ProviderKind::Codex => {
            use crate::services::codex_tui::rollout_tail::{
                find_rollout_by_session_id, find_rollout_by_session_id_under,
            };
            match root {
                Some(root) => find_rollout_by_session_id_under(root, id),
                None => find_rollout_by_session_id(id),
            }?
        }
        _ => return None,
    };
    matching_transcript(provider, id, &path)
}

fn matching_transcript(provider: &ProviderKind, id: &str, path: &Path) -> Option<PathBuf> {
    let path = path.canonicalize().ok()?;
    path.to_str()?;
    if !path.is_file() || crate::config::test_instance::environment::validate_path(&path).is_err() {
        return None;
    }
    let matches = match provider {
        ProviderKind::Claude => {
            path.file_stem().and_then(std::ffi::OsStr::to_str) == Some(id)
                && path.extension().is_some_and(|ext| ext == "jsonl")
        }
        ProviderKind::Codex => {
            crate::services::codex_tui::rollout_index::read_rollout_session_meta(&path)
                .is_some_and(|meta| meta.id.as_deref() == Some(id) && !meta.is_subagent())
        }
        _ => false,
    };
    matches.then_some(path)
}

pub(in crate::services::discord) const EXPIRED: &str = "expired_provider_session";

pub(in crate::services::discord) struct ExpiryTarget<'a> {
    pub cwd: &'a str,
    pub key: Option<&'a str>,
    pub logical: Option<&'a str>,
    pub transition: &'a tokio::sync::OwnedMutexGuard<()>,
    pub current: Option<&'a Arc<CancelToken>>,
}

pub(in crate::services::discord) async fn expire_before_resume(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    target: ExpiryTarget<'_>,
    (session_id, memento_context_loaded, reason): (
        &mut Option<String>,
        &mut bool,
        &mut &'static str,
    ),
) -> Result<bool, &'static str> {
    let eligible = matches!(provider, ProviderKind::Claude | ProviderKind::Codex);
    if !eligible {
        return Ok(false);
    }
    let Some(logical) = target.logical else {
        return Ok(false);
    };
    let pool = shared.pg_pool.as_ref();
    let id = match session_id.as_ref() {
        Some(id) => id.clone(),
        None => {
            let (Some(pool), Some(key)) = (pool, target.key) else {
                return Ok(false);
            };
            let Ok(Some(ids)) = crate::db::dispatched_sessions::load_provider_session_ids_pg(
                pool,
                key,
                Some(provider.as_str()),
            )
            .await
            else {
                return Ok(false);
            };
            let Some(id) = selector_id(&ids).filter(|_| ids.cwd.as_deref() == Some(target.cwd))
            else {
                return Ok(false);
            };
            id.to_owned()
        }
    };
    let Some(StoredExpiry(probe, expired)) = StoredExpiry::capture(
        provider.clone(),
        target.cwd.to_owned(),
        id.clone(),
        channel,
        logical.to_owned(),
    )
    .await
    else {
        return Ok(false);
    };
    use crate::services::discord::session_transition::SessionTransitionLease;
    let lease = SessionTransitionLease::borrow(shared.as_ref(), channel, target.transition)
        .map_err(|_| "expired_session_transition_changed")?;
    let turn = ExpiryTurn {
        shared: shared.clone(),
        provider: provider.clone(),
        channel,
        current: target.current.cloned(),
        #[cfg(unix)]
        cwd: target.cwd.to_owned(),
        #[cfg(unix)]
        key: target.key.map(str::to_owned),
        #[cfg(unix)]
        logical: logical.to_owned(),
        id,
        probe,
        expired,
    };
    if !turn.cached_selector_matches().await
        || !turn.quiet().await
        || !crate::services::discord::turn_finalizer::native_prepare::boot_ready(shared, channel)
            .await
    {
        return Err("expired_session_has_unresolved_input_or_new_selector");
    }
    let host =
        crate::services::turn_host::for_observation(pool, provider, channel.get(), target.key)
            .await;
    #[cfg(unix)]
    match &host {
        crate::services::turn_host::TurnHost::Tmux => turn.vacate_tmux().await?,
        crate::services::turn_host::TurnHost::Herdr(plan) => {
            turn.vacate_herdr(plan.row.as_ref(), Some(&plan.endpoint), &lease)
                .await?
        }
        crate::services::turn_host::TurnHost::Return(plan)
            if plan.record.state
                == crate::db::dispatched_sessions::hosted_execution::HostedState::Retired =>
        {
            turn.vacate_herdr(Some(&plan.row), None, &lease).await?
        }
        _ => return Err("expired_session_host_unverified"),
    }
    #[cfg(not(unix))]
    {
        if !matches!(host, crate::services::turn_host::TurnHost::Tmux)
            || !turn.still_expired().await
        {
            return Err("expired_session_host_unverified");
        }
        let _ = lease;
    }
    let mut core = shared.core.lock().await;
    if let Some(session) = core.sessions.get_mut(&channel) {
        if session
            .session_id
            .as_deref()
            .is_some_and(|current| current != turn.id.as_str())
        {
            return Err("expired_session_selector_changed");
        }
        session.clear_provider_session();
    }
    *session_id = None;
    *memento_context_loaded = false;
    *reason = EXPIRED;
    Ok(true)
}

pub(in crate::services::discord) fn permits_cold_dispatch(
    host: &crate::services::turn_host::TurnHost,
    logical: Option<&str>,
) -> bool {
    cold_dispatch(host, logical.map(tmux_presence))
}

fn tmux_presence(logical: &str) -> crate::services::session_host::HostPresence {
    use crate::services::session_host::{HostKind, HostSessionRef, host_for};
    host_for(HostKind::Tmux).presence(HostSessionRef::tmux(logical))
}

pub(super) fn cold_dispatch(
    host: &crate::services::turn_host::TurnHost,
    presence: Option<crate::services::session_host::HostPresence>,
) -> bool {
    use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, HostedState};
    use crate::services::session_host::HostPresence;
    use crate::services::turn_host::TurnHost;

    if presence != Some(HostPresence::Missing) {
        return false;
    }
    match host {
        TurnHost::Herdr(plan) => plan.row.as_ref().is_none_or(|row| match &row.record {
            HostedRecord::Legacy => true,
            HostedRecord::Known(record) => record.state == HostedState::Retired,
            HostedRecord::Unknown(_) => false,
        }),
        TurnHost::Tmux => true,
        TurnHost::Return(plan) => plan.record.state == HostedState::Retired,
        TurnHost::Refused(_) => false,
    }
}

#[derive(Clone)]
struct ExpiryTurn {
    shared: Arc<SharedData>,
    provider: ProviderKind,
    channel: ChannelId,
    current: Option<Arc<CancelToken>>,
    #[cfg(unix)]
    cwd: String,
    #[cfg(unix)]
    key: Option<String>,
    #[cfg(unix)]
    logical: String,
    id: String,
    probe: Probe,
    expired: Expired,
}

impl ExpiryTurn {
    async fn cached_selector_matches(&self) -> bool {
        self.shared
            .core
            .lock()
            .await
            .sessions
            .get(&self.channel)
            .is_none_or(|session| session.session_id.as_deref().is_none_or(|id| id == self.id))
    }

    async fn quiet(&self) -> bool {
        if !matches!(
            crate::services::discord::inflight::load_inflight_state_read_only_result(
                &self.provider,
                self.channel.get()
            ),
            Ok(None)
        ) {
            return false;
        }
        let Some(mailbox) = self.shared.mailbox_peek(self.channel) else {
            return self.current.is_none();
        };
        let Ok(snapshot) = mailbox.try_snapshot().await else {
            return false;
        };
        snapshot.pending_user_dispatch.is_none()
            && snapshot.pending_user_dispatch_source_ids.is_empty()
            && match (snapshot.cancel_token.as_ref(), self.current.as_ref()) {
                (None, None) => {
                    snapshot.active_user_message_id.is_none()
                        && snapshot.active_turn_nonce.is_none()
                        && snapshot.active_request_owner.is_none()
                        && snapshot.active_absorbed_source_ids.is_empty()
                }
                (Some(owner), Some(current)) => {
                    Arc::ptr_eq(owner, current)
                        && !crate::services::provider::cancel_requested(Some(current.as_ref()))
                }
                _ => false,
            }
    }

    async fn still_expired(&self) -> bool {
        let (probe, expired) = (self.probe.clone(), self.expired.clone());
        tokio::task::spawn_blocking(move || probe.still_expired(&expired))
            .await
            .unwrap_or(false)
    }

    #[cfg(unix)]
    async fn require_expired(&self) -> Result<(), &'static str> {
        self.still_expired()
            .await
            .then_some(())
            .ok_or("expired_session_source_changed")
    }

    #[cfg(unix)]
    async fn legacy_selector_key(&self, pool: &sqlx::PgPool, key: &str) -> Option<String> {
        let ids = legacy_selector(pool, &self.shared, &self.provider, self.channel, key).await?;
        (ids.cwd.as_deref() == Some(self.cwd.as_str())
            && selector_id(&ids) == Some(self.id.as_str()))
        .then_some(ids.resolved_session_key)
    }

    #[cfg(unix)]
    async fn vacate_tmux(&self) -> Result<(), &'static str> {
        use crate::services::session_host::{HostLiveness, HostPresence};

        let logical = self.logical.to_owned();
        let presence = tokio::task::spawn_blocking(move || tmux_presence(&logical))
            .await
            .unwrap_or(HostPresence::ProbeFailed);
        if presence == HostPresence::Missing {
            return self.require_expired().await;
        }
        if presence != HostPresence::Present {
            return Err("expired_tmux_identity_unverified");
        }
        let Some(pool) = self.shared.pg_pool.as_ref() else {
            return Err("expired_session_row_unavailable");
        };
        let Some(key) = self.key.as_deref() else {
            return Err("expired_session_key_unavailable");
        };
        let key = self
            .legacy_selector_key(pool, key)
            .await
            .ok_or("expired_tmux_identity_unverified")?;
        let verdict = crate::services::discord::inflight::keyed_teardown(
            Some(pool),
            &self.provider,
            self.channel.get(),
            Some(&key),
            &self.logical,
            Some(HostLiveness::Live),
            EXPIRED,
        )
        .await;
        if !matches!(
            verdict,
            crate::services::discord::inflight::KeyedTeardown::Cleared(_)
        ) || !adk_engine::services::tmux_turn_liveness::idle_cleanup_session_is_unoccupied(
            pool, &key,
        )
        .await
        {
            return Err("expired_tmux_may_be_occupied");
        }
        let closed = if self.provider == ProviderKind::Codex {
            let turn = self.clone();
            let runtime = tokio::runtime::Handle::current();
            tokio::task::spawn_blocking(move || {
                crate::services::codex_tui::input::try_with_composer_mutation_lock(
                    &turn.logical,
                    || runtime.block_on(turn.close_pinned_tmux(&key)),
                )
                .unwrap_or(false)
            })
            .await
            .unwrap_or(false)
        } else {
            self.close_pinned_tmux(&key).await
        };
        if !closed {
            return Err("expired_tmux_not_closed");
        }
        let name = self.logical.to_owned();
        let vacant =
            tokio::task::spawn_blocking(move || tmux_presence(&name) == HostPresence::Missing)
                .await
                .unwrap_or(false);
        vacant.then_some(()).ok_or("expired_tmux_not_vacant")
    }

    #[cfg(unix)]
    async fn close_pinned_tmux(&self, key: &str) -> bool {
        use crate::services::{
            claude::session_handoff::pinned_tmux,
            claude_tui::activity::processes,
            session_host::{HostKind, HostLiveness, HostSessionRef, host_for},
        };
        let Some(pool) = self.shared.pg_pool.as_ref() else {
            return false;
        };
        pinned_tmux::end_for_provider(
            self.provider.as_str(), &self.logical, self.channel.get(), |pin| async move {
                if !self.quiet().await
                    || !self.cached_selector_matches().await
                    || self.legacy_selector_key(pool, key).await.as_deref() != Some(key)
                    || !adk_engine::services::tmux_turn_liveness::idle_cleanup_session_is_unoccupied(pool, key).await
                {
                    return Ok(false);
                }
                let turn = self.clone();
                let idle = tokio::task::spawn_blocking(move || {
                    host_for(HostKind::Tmux).liveness(HostSessionRef::tmux(&turn.logical))
                        == HostLiveness::Live
                        && recorded_idle(
                            &turn.provider, &turn.probe, &turn.expired,
                            (&turn.logical, turn.channel.get(), pin.execution_nonce()),
                            ExpiryForeground::Tmux(&|| processes::observe(&turn.logical)),
                        )
                })
                .await
                .unwrap_or(false);
                Ok(idle && (self.expired.path().is_some()
                    || (self.cached_selector_matches().await
                        && self.legacy_selector_key(pool, key).await.as_deref() == Some(key)
                        && adk_engine::services::tmux_turn_liveness::idle_cleanup_session_is_unoccupied(pool, key).await
                        && self.quiet().await
                        && self.still_expired().await)))
            },
        )
        .await
        .is_ok()
    }

    #[cfg(unix)]
    async fn hosted_selector_matches(
        &self,
        pool: &sqlx::PgPool,
        row: &crate::db::dispatched_sessions::hosted_execution::HostedObservation,
    ) -> bool {
        let Ok(Some(ids)) = row.provider_session_ids(pool).await else {
            return false;
        };
        ids.cwd.as_deref() == Some(self.cwd.as_str()) && selector_id(&ids) == Some(self.id.as_str())
    }

    #[cfg(unix)]
    async fn vacate_herdr(
        &self,
        row: Option<&crate::db::dispatched_sessions::hosted_execution::HostedObservation>,
        endpoint: Option<&crate::services::herdr_launch::HerdrLaunchEndpoint>,
        lease: &crate::services::discord::session_transition::SessionTransitionLease<
            '_,
            SharedData,
        >,
    ) -> Result<(), &'static str> {
        use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, HostedState};
        use crate::services::discord::herdr_terminate::{self, ExecutionEnd, root_replaced};
        use crate::services::herdr_launch::retire;
        let Some(row) = row else {
            return self.vacate_tmux().await;
        };
        let record = match &row.record {
            HostedRecord::Known(record) => record,
            HostedRecord::Legacy => return self.vacate_tmux().await,
            HostedRecord::Unknown(_) => return Err("expired_herdr_row_unverified"),
        };
        let owner = &record.owner;
        let Some(root) = crate::config::runtime_root() else {
            return Err("expired_herdr_root_unavailable");
        };
        if owner.provider != self.provider.as_str()
            || owner.channel_id != self.channel.get().to_string()
            || owner.discord_token_hash != self.shared.token_hash
            || owner.logical_key != self.logical
            || std::path::Path::new(&owner.runtime_root) != root
            || crate::config::session_hosts::local_node().as_deref()
                != Some(owner.owner_node.as_str())
            || endpoint.is_some_and(|at| owner.owner_node != at.execution_node)
        {
            return Err("expired_herdr_owner_changed");
        }
        let Some(pool) = self.shared.pg_pool.as_ref() else {
            return Err("expired_session_row_unavailable");
        };
        if root_replaced::current(pool, row).await.is_err()
            || !self.hosted_selector_matches(pool, row).await
        {
            return Err("expired_herdr_row_changed");
        }
        match record.state {
            HostedState::Retired => {
                if !matches!(
                    crate::services::claude::herdr_turn::input_held(&record.execution_nonce),
                    Ok(false)
                ) {
                    return Err("expired_herdr_retirement_held");
                }
                return self.require_expired().await;
            }
            HostedState::Pending => return Err("expired_herdr_start_pending"),
            HostedState::Bound => {}
        }
        let (Some(at), Some(endpoint)) = (record.location.as_ref(), endpoint) else {
            return Err("expired_herdr_location_unavailable");
        };
        if at.execution_node != endpoint.execution_node
            || at.endpoint_config_key != endpoint.config_key
            || at.socket_addr != endpoint.socket_addr
            || at.named_session != endpoint.herdr_session
        {
            return Err("expired_herdr_endpoint_changed");
        }
        if !self.still_expired().await || !self.quiet().await {
            return Err("expired_herdr_evidence_changed");
        }
        if let Some(result) =
            crate::services::discord::recovery_engine::herdr_server_replaced::recover_expiry(
                &self.shared,
                row,
                Some(lease),
                self.current.is_some(),
            )
            .await
        {
            result?;
            return self.require_expired().await;
        }
        let proof = retire::prove(row)
            .await
            .map_err(|_| "expired_herdr_end_unverified")?;
        if proof.ended {
            let target = crate::services::claude::herdr_turn::gate(record)
                .map_err(|_| "expired_herdr_identity_unverified")?;
            if herdr_terminate::execution_end(target, record.clone()).await != ExecutionEnd::Ended {
                return Err("expired_herdr_end_unverified");
            }
            if !self.cached_selector_matches().await
                || !self.hosted_selector_matches(pool, row).await
                || !self.quiet().await
                || !self.still_expired().await
            {
                return Err("expired_herdr_evidence_changed");
            }
            let retired = retire::on_reading(pool, row, record, &proof.reading, proof.ended)
                .await
                .map_err(|_| "expired_herdr_retirement_changed")?;
            if retired.hold != crate::services::claude::herdr_turn::HoldRelease::Released {
                return Err("expired_herdr_retirement_held");
            }
            crate::services::tui_prompt_dedupe::withhold_herdr_execution(
                &self.logical,
                Some(&record.execution_nonce),
            );
            return Ok(());
        }

        self.close_live_herdr(pool, row, record, lease).await
    }

    #[cfg(unix)]
    async fn close_live_herdr(
        &self,
        pool: &sqlx::PgPool,
        row: &crate::db::dispatched_sessions::hosted_execution::HostedObservation,
        record: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
        lease: &crate::services::discord::session_transition::SessionTransitionLease<
            '_,
            SharedData,
        >,
    ) -> Result<(), &'static str> {
        use crate::services::discord::herdr_terminate;

        let holds = async {
            if !self.hosted_selector_matches(pool, row).await
                || !self.cached_selector_matches().await
                || !self.quiet().await
                || !matches!(
                    crate::services::claude::herdr_turn::input_held(&record.execution_nonce),
                    Ok(false)
                )
            {
                return false;
            }
            let Some(key) = row.session_key() else {
                return false;
            };
            if !adk_engine::services::tmux_turn_liveness::idle_cleanup_session_is_unoccupied(
                pool, key,
            )
            .await
            {
                return false;
            }
            StoredExpiry(self.probe.clone(), self.expired.clone())
                .bound_idle(record, self.provider.clone(), self.channel)
                .await
                && self.hosted_selector_matches(pool, row).await
                && self.cached_selector_matches().await
                && (self.expired.path().is_some()
                    || adk_engine::services::tmux_turn_liveness::idle_cleanup_session_is_unoccupied(pool, key).await)
                && self.quiet().await
                && (self.expired.path().is_some() || self.still_expired().await)
        };
        herdr_terminate::root_replaced::close_expired_bound(
            &self.shared,
            self.channel,
            row,
            lease,
            holds,
        )
        .await
    }
}

use adk_engine::services::session_resume::catalog::{Expired, Probe};

fn selector_id(ids: &crate::db::dispatched_sessions::ProviderSessionIds) -> Option<&str> {
    let mut known = [
        ids.raw_provider_session_id.as_deref(),
        ids.claude_session_id.as_deref(),
    ]
    .into_iter()
    .flatten()
    .filter(|id| !id.is_empty());
    let first = known.next()?;
    known.all(|id| id == first).then_some(first)
}

#[cfg(unix)]
async fn legacy_selector(
    pool: &sqlx::PgPool,
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    key: &str,
) -> Option<crate::db::dispatched_sessions::ProviderSessionIds> {
    use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, HostedState};
    use crate::services::discord::recovery_engine::herdr_server_replaced::canonical_row;
    let row = canonical_row(pool, &shared.token_hash, provider, channel).await?;
    match &row.record {
        HostedRecord::Legacy => {}
        HostedRecord::Known(record) if record.state == HostedState::Retired => {}
        _ => return None,
    }
    let ids = crate::db::dispatched_sessions::load_provider_session_ids_pg(
        pool,
        key,
        Some(provider.as_str()),
    )
    .await
    .ok()??;
    (row.session_key() == Some(ids.resolved_session_key.as_str())).then_some(ids)
}

pub(in crate::services::discord) struct StoredExpiry(Probe, Expired);

impl StoredExpiry {
    #[cfg(unix)]
    async fn from_ids(
        ids: crate::db::dispatched_sessions::ProviderSessionIds,
        provider: ProviderKind,
        channel: ChannelId,
        logical: String,
    ) -> Option<Self> {
        let native = selector_id(&ids)?.to_owned();
        Self::capture(provider, ids.cwd?, native, channel, logical).await
    }

    async fn capture(
        provider: ProviderKind,
        cwd: String,
        native: String,
        channel: ChannelId,
        logical: String,
    ) -> Option<Self> {
        tokio::task::spawn_blocking(move || {
            let probe = Probe::for_channel(provider, cwd.into(), native, channel.get(), &logical)?;
            let expired = probe.expired(std::time::SystemTime::now())?;
            Some(Self(probe, expired))
        })
        .await
        .ok()?
    }

    #[cfg(unix)]
    pub(in crate::services::discord) async fn bound_idle(
        self,
        record: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
        provider: ProviderKind,
        channel: ChannelId,
    ) -> bool {
        let Ok(target) = crate::services::claude::herdr_turn::gate(record) else {
            return false;
        };
        let (logical, nonce) = (
            record.owner.logical_key.clone(),
            record.execution_nonce.clone(),
        );
        tokio::task::spawn_blocking(move || {
            recorded_idle(
                &provider,
                &self.0,
                &self.1,
                (&logical, channel.get(), &nonce),
                ExpiryForeground::Herdr(&|| target.hold_bound_foreground_idle(true)),
            )
        })
        .await
        .unwrap_or(false)
    }
}

#[cfg(unix)]
pub(in crate::services::discord) async fn stored_bound_expiry(
    shared: &SharedData,
    row: &crate::db::dispatched_sessions::hosted_execution::HostedObservation,
) -> Option<StoredExpiry> {
    use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, HostedState};
    use crate::services::discord::herdr_terminate::root_replaced;
    let HostedRecord::Known(record) = &row.record else {
        return None;
    };
    let (provider, channel) = root_replaced::local(shared, record).ok()?;
    let pool = shared
        .pg_pool
        .as_ref()
        .filter(|_| record.state == HostedState::Bound)?;
    let ids = row.provider_session_ids(pool).await.ok()??;
    StoredExpiry::from_ids(ids, provider, channel, record.owner.logical_key.clone()).await
}

#[cfg(unix)]
pub(in crate::services::discord) async fn stored_legacy_idle_expiry(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    key: &str,
    logical: &str,
) -> bool {
    use crate::services::claude_tui::activity::processes;
    use crate::services::session_host::{
        HostKind, HostLiveness, HostPresence, HostSessionRef, host_for,
    };
    use crate::services::tui_prompt_dedupe::binding_context::{
        SpawnNonceMarker, observe_spawn_nonce_marker,
    };
    let Some(pool) = shared.pg_pool.as_ref() else {
        return false;
    };
    let Some(ids) = legacy_selector(pool, shared, provider, channel, key).await else {
        return false;
    };
    let (provider, logical) = (provider.clone(), logical.to_owned());
    let Some(StoredExpiry(probe, expired)) =
        StoredExpiry::from_ids(ids, provider.clone(), channel, logical.clone()).await
    else {
        return false;
    };
    tokio::task::spawn_blocking(move || match tmux_presence(&logical) {
        HostPresence::Missing => probe.still_expired(&expired),
        HostPresence::Present => {
            let SpawnNonceMarker::Known(nonce) = observe_spawn_nonce_marker(&logical) else {
                return false;
            };
            host_for(HostKind::Tmux).liveness(HostSessionRef::tmux(&logical)) == HostLiveness::Live
                && recorded_idle(
                    &provider,
                    &probe,
                    &expired,
                    (&logical, channel.get(), &nonce),
                    ExpiryForeground::Tmux(&|| processes::observe(&logical)),
                )
        }
        _ => false,
    })
    .await
    .unwrap_or(false)
}

#[cfg(unix)]
enum ExpiryForeground<'a> {
    Tmux(&'a dyn Fn() -> crate::services::claude_tui::activity::processes::Descendants),
    Herdr(&'a dyn Fn() -> Option<bool>),
}

#[cfg(unix)]
fn recorded_idle(
    provider: &ProviderKind,
    probe: &Probe,
    evidence: &Expired,
    (logical, channel, nonce): (&str, u64, &str),
    foreground: ExpiryForeground<'_>,
) -> bool {
    use crate::services::claude_tui::activity::processes::Descendants;
    use crate::services::codex_tui::readiness::{self, Pane, Verdict};
    use crate::services::platform::tmux::PaneLiveness;
    let Some((context, pin)) =
        binding_context::current_transcript_pin(provider.as_str(), logical, channel, nonce)
    else {
        return false;
    };
    if !probe.names_source(&pin, evidence) {
        return false;
    }
    if let ExpiryForeground::Herdr(observe) = &foreground
        && observe() != Some(true)
    {
        return false;
    }
    let idle = match (evidence.path(), provider, foreground) {
        (None, _, ExpiryForeground::Tmux(observe)) => observe() == Descendants::NoneObserved,
        (None, _, ExpiryForeground::Herdr(_)) => true,
        (_, ProviderKind::Claude, _) => {
            crate::services::claude_tui::activity::recorded_idle(&context, &pin)
        }
        (_, ProviderKind::Codex, foreground) => matches!(
            readiness::decide(
                Pane {
                    liveness: PaneLiveness::Live,
                    nonce: Some(nonce.to_owned()),
                    floor: Some(context.created_at),
                    source: pin.path.clone(),
                    children: &|| match &foreground {
                        ExpiryForeground::Tmux(observe) => observe(),
                        ExpiryForeground::Herdr(_) => Descendants::Unknown,
                    },
                },
                chrono::Utc::now(),
            ),
            Verdict::Idle(_)
        ),
        _ => false,
    };
    idle && binding_context::current_transcript_pin(provider.as_str(), logical, channel, nonce)
        .as_ref()
        == Some(&(context, pin))
        && probe.still_expired(evidence)
}

#[cfg(test)]
#[path = "router/message_handler/intake_turn/session_preparation/expiry_tests.rs"]
mod expiry_tests;
