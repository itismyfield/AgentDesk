use crate::services::session_host::{current_tmux_owner_marker, with_tmux_source_authority};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use poise::serenity_prelude::{ChannelId, MessageId};

use super::{SharedData, session_identity::SessionIdentity, session_locator};
use crate::db::dispatched_sessions::{ProviderSessionIds, load_provider_session_ids_pg};
use crate::db::session_transcripts::{
    PreviousProviderSession, RecentContextBoundary, RecentContextBoundaryKind,
    record_recent_context_boundary,
};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::tui_prompt_dedupe::{binding_context, hosted_source};
#[cfg(unix)]
use adk_engine::services::session_selector_validity::idle_cleanup_session_is_unoccupied;
use adk_engine::services::session_selector_validity::{
    AgeEvidence, Expired, Probe, selected_provider_session,
};

#[derive(Clone, Copy, Default)]
pub struct Selection<'a> {
    pub key: Option<&'a str>,
    pub session_id: Option<&'a str>,
    pub cwd: Option<&'a Path>,
    pub logical: Option<&'a str>,
}

pub(super) async fn reset_shared_for_retry(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    key: Option<&str>,
    fallback: Option<&str>,
) -> Option<String> {
    let (stale, cwd) = {
        let data = shared.core.lock().await;
        let session = data.sessions.get(&channel);
        (
            session.and_then(|s| s.session_id.clone()),
            session.and_then(|s| s.current_path.clone()),
        )
    };
    let selection = Selection {
        key,
        session_id: stale.as_deref().or(fallback),
        cwd: cwd.as_deref().map(Path::new),
        ..Default::default()
    };
    record_resume_failure(shared, provider, channel, selection).await;
    let mut data = shared.core.lock().await;
    if let Some(session) = data.sessions.get_mut(&channel)
        && session.session_id == stale
    {
        session.clear_provider_session();
        shared.archive_replaced_session(provider, channel, (selection.session_id, None), None);
    }
    stale
}

pub async fn record_resume_failure(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    selection: Selection<'_>,
) {
    let selected = selection.session_id.and_then(nonempty);
    let previous =
        resolve_for_channel(shared, provider, channel, selection, selected.is_some()).await;
    let previous_session = previous.unwrap_or_else(|error| {
        tracing::warn!(%channel, %error, "could not capture failed provider session");
        selected.map(|id| PreviousProviderSession {
            provider: provider.as_str().to_owned(),
            session_id: id.to_owned(),
            path: None,
        })
    });
    record_boundary(
        shared,
        channel,
        RecentContextBoundaryKind::ResumeFailed,
        previous_session,
    )
    .await;
}

async fn record_boundary(
    shared: &SharedData,
    channel: ChannelId,
    kind: RecentContextBoundaryKind,
    previous_session: Option<PreviousProviderSession>,
) {
    let boundary = RecentContextBoundary {
        kind,
        previous_session,
    };
    if let Err(error) = record_recent_context_boundary(
        shared.pg_pool.as_ref(),
        &channel.get().to_string(),
        &boundary,
    )
    .await
    {
        tracing::warn!(%channel, ?kind, %error, "could not persist recent context boundary");
    }
}

pub async fn for_channel(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    selection: Selection<'_>,
) -> Result<Option<PreviousProviderSession>, String> {
    resolve_for_channel(shared, provider, channel, selection, false).await
}

async fn resolve_for_channel(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    selection: Selection<'_>,
    prefer_selected: bool,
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
    let identity = ids
        .as_ref()
        .map(|ids| ids.resolved_session_key.as_str())
        .or(key.as_deref())
        .and_then(SessionIdentity::parse);
    if ids
        .as_ref()
        .and_then(|ids| ids.channel_id.as_deref())
        .is_some_and(|stored| stored != channel.get().to_string())
        || identity.as_ref().is_some_and(|owner| {
            !session_locator::matches_namespace(owner, &shared.token_hash, provider)
        })
    {
        return Err("previous session selector belongs to another owner".into());
    }
    capture(
        provider,
        channel,
        ids,
        Selection {
            key: None,
            logical: identity
                .as_ref()
                .map(|owner| owner.tmux_name.as_str())
                .or(logical),
            session_id: selection.session_id.or(memory_id.as_deref()),
            cwd: selection.cwd.or(memory_cwd.as_deref().map(Path::new)),
        },
        prefer_selected,
        None,
    )
    .await
}

#[cfg(unix)]
pub async fn for_hosted_execution(
    pool: &sqlx::PgPool,
    provider: &ProviderKind,
    channel: ChannelId,
    row: &crate::db::dispatched_sessions::hosted_execution::HostedObservation,
) -> Result<Option<PreviousProviderSession>, String> {
    use crate::db::dispatched_sessions::hosted_execution::HostedRecord;
    let HostedRecord::Known(execution) = &row.record else {
        return Ok(None);
    };
    if execution.owner.channel_id != channel.get().to_string()
        || execution.owner.provider != provider.as_str()
    {
        return Err("hosted previous session belongs to another owner".into());
    }
    let ids = row
        .provider_session_ids(pool)
        .await?
        .ok_or("hosted previous session changed during capture")?;
    capture(
        provider,
        channel,
        Some(ids),
        Selection {
            logical: Some(&execution.owner.logical_key),
            ..Selection::default()
        },
        false,
        Some(&execution.execution_nonce),
    )
    .await
}

async fn capture(
    provider: &ProviderKind,
    channel: ChannelId,
    stored: Option<ProviderSessionIds>,
    selection: Selection<'_>,
    prefer_selected: bool,
    execution_nonce: Option<&str>,
) -> Result<Option<PreviousProviderSession>, String> {
    let provider = provider.clone();
    let logical = selection.logical.map(str::to_owned);
    let fallback_id = selection.session_id.and_then(nonempty).map(str::to_owned);
    let fallback_cwd = selection.cwd.map(Path::to_path_buf);
    let execution_nonce = execution_nonce.map(str::to_owned);
    let capture_session = hosted_source::capture_session_in_context(channel.get());
    tokio::task::spawn_blocking(move || {
        let observed = logical.as_deref().map_or(Ok(None), |logical| {
            execution_context(&provider, channel, logical, execution_nonce.as_deref())
        });
        let context = observed.as_ref().ok().and_then(Option::as_ref);
        let root = context.and_then(|context| context.provider_root.as_deref());
        let selected = stored
            .as_ref()
            .filter(|_| !prefer_selected)
            .and_then(|ids| {
                selected_provider_session(Some(provider.as_str()), ids, root.and_then(Path::parent))
            })
            .or(fallback_id.as_deref());
        let pinned = context.and_then(|context| {
            let id = selected.map(str::to_owned).or_else(|| {
                crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(
                    &context.tmux_session,
                )
                .and_then(|binding| binding.session_id)
                .or_else(|| context.expected_native_session_id.clone())
            })?;
            capture_session(context, &id)
        });
        let id = selected.or_else(|| pinned.as_ref().map(|pin| pin.source.session_id.as_str()))?;
        let cwd = stored
            .as_ref()
            .and_then(|ids| ids.cwd.as_deref().and_then(nonempty).map(Path::new))
            .or(fallback_cwd.as_deref());
        let path = match &observed {
            Ok(Some(_)) => pinned
                .as_ref()
                .and_then(|binding| matching_transcript(&provider, id, &binding.source.path, root)),
            Ok(None)
                if logical
                    .as_deref()
                    .is_none_or(|name| default_account(&provider, name, id)) =>
            {
                find_transcript(&provider, id, cwd)
            }
            _ => None,
        };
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

fn default_account(provider: &ProviderKind, logical: &str, id: &str) -> bool {
    use crate::domain::provider_auth_profile::DEFAULT_PROFILE_ID;
    use crate::services::tmux_common;
    #[cfg(unix)]
    if *provider == ProviderKind::Claude {
        return tmux_common::claude_session_auth_matches(logical, id, DEFAULT_PROFILE_ID)
            .unwrap_or(false);
    }
    #[cfg(not(unix))]
    let _ = (provider, id);
    tmux_common::tmux_session_auth_profile_matches(logical, DEFAULT_PROFILE_ID)
}

fn execution_context(
    provider: &ProviderKind,
    channel: ChannelId,
    logical: &str,
    nonce: Option<&str>,
) -> Result<Option<binding_context::BindingContext>, ()> {
    with_tmux_source_authority(logical, |_| {
        let observed;
        let nonce = match nonce {
            Some(nonce) => nonce,
            None => {
                observed = match binding_context::observe_spawn_nonce_marker(logical) {
                    binding_context::SpawnNonceMarker::Known(nonce) => nonce,
                    binding_context::SpawnNonceMarker::Absent => return Ok(None),
                    binding_context::SpawnNonceMarker::Unreadable => return Err(()),
                };
                &observed
            }
        };
        let context =
            binding_context::execution_context(provider.as_str(), nonce).map_err(|_| ())?;
        (context.provider == provider.as_str()
            && context.execution_nonce == nonce
            && context.channel_id == Some(channel.get())
            && context.tmux_session == logical
            && context.owner_runtime_root == current_tmux_owner_marker())
        .then_some(Some(context))
        .ok_or(())
    })
}

fn find_transcript(provider: &ProviderKind, id: &str, cwd: Option<&Path>) -> Option<PathBuf> {
    uuid::Uuid::parse_str(id).ok()?;
    let path = match provider {
        ProviderKind::Claude => {
            crate::services::claude_tui::transcript_tail::claude_transcript_path(cwd?, id, None)
                .ok()?
        }
        ProviderKind::Codex => {
            crate::services::codex_tui::rollout_tail::find_rollout_by_session_id(id)?
        }
        _ => return None,
    };
    matching_transcript(provider, id, &path, None)
}

fn matching_transcript(
    provider: &ProviderKind,
    id: &str,
    path: &Path,
    root: Option<&Path>,
) -> Option<PathBuf> {
    if !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let root = root.map(Path::to_owned).or_else(|| match provider {
        ProviderKind::Claude => crate::services::claude_tui::transcript_tail::default_claude_home()
            .map(|home| home.join("projects")),
        ProviderKind::Codex => {
            crate::services::codex_tui::rollout_tail::default_codex_sessions_dir()
        }
        _ => None,
    })?;
    let canonical_root = root.canonicalize().ok()?;
    let relative = path
        .strip_prefix(&root)
        .or_else(|_| path.strip_prefix(&canonical_root))
        .ok()?;
    let path = path.canonicalize().ok()?;
    if path != canonical_root.join(relative) {
        return None;
    }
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

pub const EXPIRED: &str = "expired_provider_session";

pub struct ExpiryTarget<'a> {
    pub cwd: &'a str,
    pub key: Option<&'a str>,
    pub logical: Option<&'a str>,
    pub transition: &'a tokio::sync::OwnedMutexGuard<()>,
    pub current: Option<&'a Arc<CancelToken>>,
    pub queued: Option<(MessageId, &'a [MessageId])>,
}

pub async fn expire_before_resume(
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
    if !matches!(provider, ProviderKind::Claude | ProviderKind::Codex) {
        return Ok(false);
    }
    let Some(logical) = target.logical else {
        return Ok(false);
    };
    #[cfg(unix)]
    if !matches!(
        super::external_adopt::external_owned(shared, channel).await,
        Ok(false)
    ) {
        return Ok(false);
    }
    let pool = shared.pg_pool.as_ref();
    let stored = match (pool, target.key) {
        (Some(pool), Some(key)) => {
            match load_provider_session_ids_pg(pool, key, Some(provider.as_str())).await {
                Ok(ids) => ids,
                Err(_) => return Ok(false),
            }
        }
        _ => None,
    };
    let stored = stored.filter(|ids| {
        ids.channel_id
            .as_deref()
            .is_none_or(|owner| owner == channel.get().to_string())
            && ids
                .discord_token_hash
                .as_deref()
                .is_none_or(|token| token == shared.token_hash)
            && SessionIdentity::parse(&ids.resolved_session_key).is_none_or(|owner| {
                session_locator::matches_namespace(&owner, &shared.token_hash, provider)
            })
    });
    let stored_id = stored
        .as_ref()
        .and_then(|ids| selected_provider_session(Some(provider.as_str()), ids, None));
    let Some(id) = session_id.as_deref().or(stored_id).map(str::to_owned) else {
        return Ok(false);
    };
    let mut cwds = vec![target.cwd.to_owned()];
    if let Some(ids) = &stored
        && stored_id == Some(id.as_str())
    {
        if let Some(cwd) = &ids.cwd {
            cwds.push(cwd.clone());
        }
        if let Some(prior) = super::session_runtime::restore_cwd::prior_selector_cwd(
            shared,
            channel,
            provider,
            &ids.resolved_session_key,
            &id,
        )
        .await
        {
            cwds.push(prior);
        }
    }
    let Some(expiry) = StoredExpiry::capture(
        provider.clone(),
        cwds.clone(),
        id.clone(),
        channel,
        logical.to_owned(),
    )
    .await
    else {
        return Ok(false);
    };
    if stored_id.is_some_and(|current| current != id) {
        return Err("expired_session_selector_changed");
    }
    if !Arc::ptr_eq(
        tokio::sync::OwnedMutexGuard::mutex(target.transition),
        &shared.session_transition_locks.lock(channel),
    ) {
        return Err("expired_session_transition_changed");
    }
    let turn = ExpiryTurn {
        shared: shared.clone(),
        provider: provider.clone(),
        channel,
        current: target.current.cloned(),
        queued: target.queued.map(|(id, sources)| (id, Arc::from(sources))),
        #[cfg(unix)]
        cwds,
        #[cfg(unix)]
        key: target.key.map(str::to_owned),
        #[cfg(unix)]
        logical: logical.to_owned(),
        id,
        expiry,
    };
    if !turn.cached_selector_matches().await {
        return Err("expired_session_selector_changed");
    }
    if !turn.quiet().await {
        tracing::warn!(%channel, "skipping automatic expiry with pending input");
        return Ok(false);
    }
    let host =
        crate::services::turn_host::for_observation(pool, provider, channel.get(), target.key)
            .await;
    #[cfg(unix)]
    {
        use crate::services::turn_host::TurnHost;
        let (vacated, row) = match &host {
            TurnHost::Tmux => (turn.vacate_tmux().await, None),
            TurnHost::Herdr(plan) => (
                turn.vacate_herdr(plan.row.as_ref(), Some(&plan.endpoint), target.transition)
                    .await,
                plan.row.as_ref(),
            ),
            TurnHost::Return(plan)
                if plan.record.state
                    == crate::db::dispatched_sessions::hosted_execution::HostedState::Retired =>
            {
                (
                    turn.vacate_herdr(Some(&plan.row), None, target.transition)
                        .await,
                    Some(&plan.row),
                )
            }
            _ => return Err("expired_session_host_unverified"),
        };
        if let Err(error) = vacated {
            let why = retained_expiry_reason(error).ok_or(error)?;
            let pool = turn.expiry_pool()?;
            let same_owner = match row {
                Some(row)
                    if !matches!(
                        row.record,
                        crate::db::dispatched_sessions::hosted_execution::HostedRecord::Legacy
                    ) =>
                {
                    super::herdr_terminate::root_replaced::current(pool, row)
                        .await
                        .is_ok()
                        && turn.hosted_selector_matches(pool, row).await
                }
                _ => match turn.key.as_deref() {
                    Some(key) => turn.legacy_selector_key(pool, key).await.is_some(),
                    None => false,
                },
            };
            if !same_owner || !turn.cached_selector_matches().await {
                return Err("expired_session_owner_or_selector_changed");
            }
            tracing::warn!(%channel, reason = why, "skipping automatic expiry; retaining current session");
            return Ok(false);
        }
    }
    #[cfg(not(unix))]
    {
        if !matches!(host, crate::services::turn_host::TurnHost::Tmux)
            || !turn.still_expired().await
        {
            return Err("expired_session_host_unverified");
        }
    }
    if !turn.cached_selector_matches().await {
        return Err("expired_session_selector_changed");
    }
    if pool.is_some() {
        record_boundary(
            shared,
            channel,
            RecentContextBoundaryKind::ContextSevered,
            Some(PreviousProviderSession {
                provider: provider.as_str().to_owned(),
                session_id: turn.id.clone(),
                path: turn.expiry.transcript(),
            }),
        )
        .await;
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
    shared.archive_replaced_session(provider, channel, (Some(&turn.id), None), None);
    *session_id = None;
    *memento_context_loaded = false;
    *reason = EXPIRED;
    Ok(true)
}

#[cfg(unix)]
fn retained_expiry_reason(reason: &'static str) -> Option<&'static str> {
    Some(match reason {
        "expired_herdr_not_closed" => "live_pane_retained",
        "expired_herdr_termination_disabled" => "termination_disabled",
        "expired_herdr_evidence_changed" => "source_or_input_changed",
        "expired_herdr_start_pending" => "start_pending",
        "expired_tmux_not_closed" => "live_session_retained",
        "expired_tmux_may_be_occupied" => "session_may_be_occupied",
        _ => return None,
    })
}

pub fn tmux_missing(logical: &str) -> bool {
    tmux_presence(logical) == crate::services::session_host::HostPresence::Missing
}

fn tmux_presence(logical: &str) -> crate::services::session_host::HostPresence {
    use crate::services::session_host::{HostKind, HostSessionRef, host_for};
    host_for(HostKind::Tmux).presence(HostSessionRef::tmux(logical))
}

#[derive(Clone)]
struct ExpiryTurn {
    shared: Arc<SharedData>,
    provider: ProviderKind,
    channel: ChannelId,
    current: Option<Arc<CancelToken>>,
    queued: Option<(MessageId, Arc<[MessageId]>)>,
    #[cfg(unix)]
    cwds: Vec<String>,
    #[cfg(unix)]
    key: Option<String>,
    #[cfg(unix)]
    logical: String,
    id: String,
    expiry: StoredExpiry,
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
        if !super::host_teardown_gate::expiry_inflight_empty(&self.provider, self.channel) {
            return false;
        }
        let Some(mailbox) = self.shared.mailbox_peek(self.channel) else {
            return self.current.is_none() && self.queued.is_none();
        };
        let Ok(snapshot) = mailbox.try_snapshot().await else {
            return false;
        };
        Self::quiet_input(&snapshot, self.current.as_ref(), self.queued.as_ref())
    }

    fn quiet_input(
        snapshot: &super::ChannelMailboxSnapshot,
        current: Option<&Arc<CancelToken>>,
        queued: Option<&(MessageId, Arc<[MessageId]>)>,
    ) -> bool {
        let dispatch_matches = match queued {
            Some((id, sources)) => {
                current.is_none()
                    && snapshot.pending_user_dispatch_lease_held_by_caller
                    && snapshot.pending_user_dispatch == Some(*id)
                    && snapshot.pending_user_dispatch_source_ids.as_slice() == sources.as_ref()
            }
            None => {
                snapshot.pending_user_dispatch.is_none()
                    && snapshot.pending_user_dispatch_source_ids.is_empty()
            }
        };
        dispatch_matches
            && match (snapshot.cancel_token.as_ref(), current) {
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
        let expiry = self.expiry.clone();
        tokio::task::spawn_blocking(move || expiry.still_expired())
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
        self.selector_matches(&ids, true)
            .then_some(ids.resolved_session_key)
    }

    #[cfg(unix)]
    fn expiry_pool(&self) -> Result<&sqlx::PgPool, &'static str> {
        let pool = self.shared.pg_pool.as_ref();
        pool.ok_or("expired_session_row_unavailable")
    }

    #[cfg(unix)]
    async fn vacate_tmux(&self) -> Result<(), &'static str> {
        use crate::services::session_host::HostPresence;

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
        let pool = self.expiry_pool()?;
        let key = self.key.as_deref();
        let key = self
            .legacy_selector_key(pool, key.ok_or("expired_session_key_unavailable")?)
            .await
            .ok_or("expired_tmux_identity_unverified")?;
        if !super::host_teardown_gate::expiry_legacy_clear(
            pool,
            &self.provider,
            self.channel,
            &key,
            &self.logical,
            EXPIRED,
        )
        .await
            || !idle_cleanup_session_is_unoccupied(pool, &key).await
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
        pinned_tmux::end(
            self.provider.as_str(),
            &self.logical,
            self.channel.get(),
            None,
            |_, nonce| async move {
                if !self.quiet().await
                    || !self.cached_selector_matches().await
                    || self.legacy_selector_key(pool, key).await.as_deref() != Some(key)
                    || !idle_cleanup_session_is_unoccupied(pool, key).await
                {
                    return Ok(false);
                }
                let turn = self.clone();
                let idle = tokio::task::spawn_blocking(move || {
                    host_for(HostKind::Tmux).liveness(HostSessionRef::tmux(&turn.logical))
                        == HostLiveness::Live
                        && recorded_idle(
                            &turn.provider,
                            &turn.expiry,
                            (&turn.logical, turn.channel.get(), &nonce),
                            ExpiryForeground::Tmux(&|| processes::observe(&turn.logical)),
                        )
                })
                .await
                .unwrap_or(false);
                Ok(idle
                    && self.cached_selector_matches().await
                    && self.legacy_selector_key(pool, key).await.as_deref() == Some(key)
                    && idle_cleanup_session_is_unoccupied(pool, key).await
                    && self.quiet().await
                    && self.still_expired().await)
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
        use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, HostedState};
        let live = matches!(&row.record, HostedRecord::Known(record) if record.state == HostedState::Bound);
        self.selector_matches(&ids, live)
    }

    #[cfg(unix)]
    fn selector_matches(&self, ids: &ProviderSessionIds, live: bool) -> bool {
        selected_provider_session(Some(self.provider.as_str()), ids, None) == Some(self.id.as_str())
            && (!live
                || ids.cwd.as_deref().is_none_or(|cwd| {
                    self.cwds.iter().any(|known| {
                        known == cwd
                            || std::fs::canonicalize(cwd)
                                .is_ok_and(|path| std::fs::canonicalize(known).ok() == Some(path))
                    })
                }))
    }

    #[cfg(unix)]
    async fn vacate_herdr(
        &self,
        row: Option<&crate::db::dispatched_sessions::hosted_execution::HostedObservation>,
        endpoint: Option<&crate::services::herdr_launch::HerdrLaunchEndpoint>,
        lease: &tokio::sync::OwnedMutexGuard<()>,
    ) -> Result<(), &'static str> {
        use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, HostedState};
        use crate::services::discord::herdr_terminate::{self, ExecutionEnd, root_replaced};
        use crate::services::herdr_launch::retire;
        let Some(row) = row else {
            return self.vacate_tmux().await;
        };
        let record = match &row.record {
            HostedRecord::Known(record) if record.external().is_some() => {
                return Err(crate::services::session_host::EXTERNAL_OWNED);
            }
            HostedRecord::Known(record) => record,
            HostedRecord::Legacy => return self.vacate_tmux().await,
            HostedRecord::Unknown(_) => return Err("expired_herdr_row_unverified"),
        };
        let owner = &record.owner;
        let root = crate::config::runtime_root().ok_or("expired_herdr_root_unavailable")?;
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
        let pool = self.expiry_pool()?;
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
            if herdr_terminate::execution_end(target, (**record).clone()).await
                != ExecutionEnd::Ended
            {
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
        lease: &tokio::sync::OwnedMutexGuard<()>,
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
            if !idle_cleanup_session_is_unoccupied(pool, key).await {
                return false;
            }
            self.expiry
                .clone()
                .bound_idle(record, self.provider.clone(), self.channel)
                .await
                && self.hosted_selector_matches(pool, row).await
                && self.cached_selector_matches().await
                && idle_cleanup_session_is_unoccupied(pool, key).await
                && self.quiet().await
                && self.still_expired().await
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

#[derive(Clone)]
pub struct StoredExpiry(Vec<(Probe, Option<Expired>)>);

impl StoredExpiry {
    fn transcript(&self) -> Option<PathBuf> {
        let mut found = self.0.iter().filter_map(|(_, old)| old.as_ref());
        let path = found.next()?.path().canonicalize().ok()?;
        found.next().is_none().then_some(path)
    }

    fn still_expired(&self) -> bool {
        let now = std::time::SystemTime::now();
        self.0
            .iter()
            .all(|(probe, old)| match (old, probe.age_evidence(now)) {
                (Some(old), AgeEvidence::Old(current)) => old == &current,
                (None, AgeEvidence::Missing) => true,
                _ => false,
            })
    }

    async fn capture(
        provider: ProviderKind,
        cwds: Vec<String>,
        native: String,
        channel: ChannelId,
        logical: String,
    ) -> Option<Self> {
        tokio::task::spawn_blocking(move || {
            let homes =
                super::org_schema::launch_homes(provider.clone(), Some(channel.get()), &logical)
                    .ok()?;
            let now = std::time::SystemTime::now();
            let mut evidence = Vec::with_capacity(homes.len());
            for home in homes {
                let probe = Probe::in_home(
                    provider.as_str(),
                    PathBuf::from(cwds.first()?),
                    native.clone(),
                    home,
                    crate::services::codex_tui::session::prove_codex_rollout_by_session_id,
                )?;
                let probe = cwds
                    .iter()
                    .skip(1)
                    .fold(probe, |probe, cwd| probe.with_fallback_cwd(cwd.into()));
                let old = match probe.age_evidence(now) {
                    AgeEvidence::Old(old) => Some(old),
                    AgeEvidence::Missing => None,
                    AgeEvidence::NotOldOrUnknown => return None,
                };
                evidence.push((probe, old));
            }
            evidence
                .iter()
                .any(|(_, old)| old.is_some())
                .then_some(Self(evidence))
        })
        .await
        .ok()?
    }

    #[cfg(unix)]
    pub async fn bound_idle(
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
                &self,
                (&logical, channel.get(), &nonce),
                ExpiryForeground::Herdr(&|| target.foreground_idle(true)),
            )
        })
        .await
        .unwrap_or(false)
    }
}

#[cfg(unix)]
enum ExpiryForeground<'a> {
    Tmux(&'a dyn Fn() -> crate::services::claude_tui::activity::processes::Descendants),
    Herdr(&'a dyn Fn() -> Option<bool>),
}

#[cfg(unix)]
fn recorded_idle(
    provider: &ProviderKind,
    expiry: &StoredExpiry,
    (logical, channel, nonce): (&str, u64, &str),
    foreground: ExpiryForeground<'_>,
) -> bool {
    use crate::services::claude_tui::activity::{self, processes::Descendants};
    use crate::services::codex_tui::readiness::{self, Pane, Verdict};
    use crate::services::platform::tmux::PaneLiveness;
    let observe_source = || {
        binding_context::current_transcript_pin(
            provider.as_str(),
            logical,
            channel,
            nonce,
            |context| {
                let fold =
                    crate::services::tui_prompt_dedupe::binding_events::codex::read_ownership(
                        context,
                    )
                    .ok()?;
                (!fold.conflicted && fold.pending.is_empty()).then_some(fold.verified?.source)
            },
        )
    };
    let Some((context, pin)) = observe_source() else {
        return false;
    };
    if !expiry.0.iter().any(|(probe, old)| {
        old.as_ref()
            .is_some_and(|old| probe.names_source(&pin, old))
    }) {
        return false;
    }
    let children: &dyn Fn() -> Descendants = match foreground {
        ExpiryForeground::Tmux(observe) if observe() == Descendants::NoneObserved => observe,
        ExpiryForeground::Herdr(observe) if observe() == Some(true) => &|| Descendants::Unknown,
        _ => return false,
    };
    let idle = match provider {
        ProviderKind::Claude => activity::recorded_idle(activity::RecordedBinding {
            context: &context,
            pin: &pin,
        }),
        ProviderKind::Codex => matches!(
            readiness::decide(
                Pane {
                    liveness: PaneLiveness::Live,
                    nonce: Some(nonce.to_owned()),
                    floor: Some(context.created_at),
                    source: pin.path.clone(),
                    children,
                },
                chrono::Utc::now(),
            ),
            Verdict::Idle(_)
        ),
        _ => false,
    };
    idle && observe_source().as_ref() == Some(&(context, pin)) && expiry.still_expired()
}

#[cfg(test)]
#[path = "router/message_handler/intake_turn/session_preparation/expiry_tests.rs"]
mod expiry_tests;
