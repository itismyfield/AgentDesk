use crate::domain::provider::SessionFile;
use crate::services::session_host::{current_tmux_owner_marker, with_tmux_source_authority};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use poise::serenity_prelude::{ChannelId, MessageId};

#[cfg(unix)]
use super::recovery_engine::herdr_server_replaced::{canonical_lookup, canonical_row};
use super::{SharedData, session_identity::SessionIdentity, session_locator};
use crate::db::dispatched_sessions::{ProviderSessionIds, load_provider_session_ids_pg};
use crate::db::session_transcripts::{
    PreviousProviderSession, RecentContextBoundary, RecentContextBoundaryKind,
    record_recent_context_boundary,
};
use crate::services::agy_acp::session_files;
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::tui_prompt_dedupe::{binding_context, hosted_source};
use adk_engine::services::session_selector_validity::idle_cleanup_session_is_unoccupied;
use adk_engine::services::session_selector_validity::{
    AgeEvidence, Expired, Probe, agy_profile, selected_provider_session,
};

#[derive(Clone, Copy, Default)]
pub struct Selection<'a> {
    pub key: Option<&'a str>,
    pub session_id: Option<&'a str>,
    pub cwd: Option<&'a Path>,
    pub logical: Option<&'a str>,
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
            _ if provider == ProviderKind::Antigravity => find_transcript(&provider, id, cwd),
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
    let path = match provider.session_feature(|f| f.transcript).ok()? {
        SessionFile::Projects => {
            crate::services::claude_tui::transcript_tail::claude_transcript_path(cwd?, id, None)
                .ok()?
        }
        SessionFile::Rollouts => {
            crate::services::codex_tui::rollout_tail::find_rollout_by_session_id(id)?
        }
        SessionFile::Conversations => session_files::transcript_path(&agy_profile()?, id)?,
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
    let method = provider.session_feature(|f| f.transcript).ok()?;
    let root = root.map(Path::to_owned).or_else(|| match method {
        SessionFile::Projects => {
            crate::services::claude_tui::transcript_tail::default_claude_home()
                .map(|home| home.join("projects"))
        }
        SessionFile::Rollouts => {
            crate::services::codex_tui::rollout_tail::default_codex_sessions_dir()
        }
        SessionFile::Conversations => {
            agy_profile().map(|profile| session_files::conversations_root(&profile))
        }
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
    let matches = match method {
        SessionFile::Projects => {
            path.file_stem().and_then(std::ffi::OsStr::to_str) == Some(id)
                && path.extension().is_some_and(|ext| ext == "jsonl")
        }
        SessionFile::Rollouts => {
            crate::services::codex_tui::rollout_index::read_rollout_session_meta(&path)
                .is_some_and(|meta| meta.id.as_deref() == Some(id) && !meta.is_subagent())
        }
        SessionFile::Conversations => session_files::transcript_path(Path::new(""), id)
            .is_some_and(|expected| path.ends_with(expected)),
    };
    matches.then_some(path)
}

pub const EXPIRED: &str = "expired_provider_session";

pub struct ExpiryTarget<'a> {
    pub mode: crate::services::turn_host::ExecutionMode,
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
    let agy = *provider == ProviderKind::Antigravity;
    let recorded_logical = target
        .key
        .filter(|_| agy)
        .and_then(super::session_identity::tmux_name_from_session_key);
    let Some(logical) = target.logical.or(recorded_logical.as_deref()) else {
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
    let cached_id = session_id.as_deref();
    let selected = if agy {
        stored_id.or(cached_id)
    } else {
        cached_id.or(stored_id)
    };
    let Some(id) = selected.map(str::to_owned) else {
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
        cwds,
        #[cfg(unix)]
        key: target.key.map(str::to_owned),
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
    let host = crate::services::turn_host::for_observation_in_mode(
        pool,
        provider,
        channel.get(),
        target.key,
        target.mode,
    );
    #[cfg(unix)]
    {
        use crate::db::dispatched_sessions::hosted_execution::HostedLookup;
        use crate::services::turn_host::TurnHost;
        let host = if agy { None } else { Some(host.await) };
        let recorded = match pool.filter(|_| agy) {
            Some(pool) => {
                match canonical_lookup(pool, &shared.token_hash, provider, channel).await {
                    HostedLookup::Found(row) => Some(row),
                    HostedLookup::Missing => None,
                    HostedLookup::Unknown(_) | HostedLookup::Conflict(_) => return Ok(false),
                }
            }
            None => None,
        };
        let (vacated, row) = match &host {
            None => (
                turn.vacate_herdr(
                    recorded.as_ref(),
                    recorded_agy_endpoint(channel).as_ref(),
                    target.transition,
                )
                .await,
                recorded.as_ref(),
            ),
            Some(TurnHost::NonTerminal) => (turn.require_expired().await, None),
            Some(TurnHost::Hosted(plan)) => (
                turn.vacate_herdr(plan.row.as_ref(), Some(&plan.endpoint), target.transition)
                    .await,
                plan.row.as_ref(),
            ),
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
        if let Some(row) = &recorded {
            turn.forget_recorded_selector(row).await?;
        }
    }
    #[cfg(not(unix))]
    if agy {
        use crate::db::dispatched_sessions::hosted_execution::{
            HostedLookup, HostedLookupKey, load_hosted_execution_pg,
        };
        let pool = turn.expiry_pool()?;
        let raw = channel.get().to_string();
        let identity = crate::db::dispatched_session_canonical_identity::CanonicalSessionIdentity {
            kind: crate::db::dispatched_session_canonical_identity::SessionIdentityKind::DiscordChannel,
            discord_token_hash: &shared.token_hash,
            channel_id: &raw,
        };
        let key = HostedLookupKey::Canonical {
            provider: provider.as_str(),
            identity,
        };
        let row = match load_hosted_execution_pg(pool, key).await {
            HostedLookup::Found(row) => Some(row),
            HostedLookup::Missing => None,
            HostedLookup::Unknown(_) | HostedLookup::Conflict(_) => return Ok(false),
        };
        if let Err(error) = turn.vacate_relay(row.as_ref()).await {
            let why = retained_expiry_reason(error).ok_or(error)?;
            tracing::warn!(%channel, reason = why, "skipping automatic expiry; retaining current session");
            return Ok(false);
        }
        if let Some(row) = &row {
            turn.forget_recorded_selector(row).await?;
        }
    } else if !matches!(
        host.await,
        crate::services::turn_host::TurnHost::NonTerminal
    ) || !turn.still_expired().await
    {
        return Err("expired_session_host_unverified");
    }
    if !turn.cached_selector_matches().await {
        return Err("expired_session_selector_changed");
    }
    if let Some(pool) = pool {
        #[cfg(unix)]
        crate::services::session_host::terminal_switch::forget_conversation(pool, channel.get())
            .await
            .map_err(|_| "expired_session_move_unsaved")?;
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
        if !turn.owns_cached(session.session_id.as_deref()) {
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

fn retained_expiry_reason(reason: &'static str) -> Option<&'static str> {
    Some(match reason {
        "expired_herdr_not_closed" => "live_pane_retained",
        "expired_herdr_termination_disabled" => "termination_disabled",
        "expired_herdr_evidence_changed" => "source_or_input_changed",
        "expired_herdr_start_pending" => "start_pending",
        "expired_herdr_location_unavailable" => "endpoint_unavailable",
        _ => return None,
    })
}

#[derive(Clone)]
struct ExpiryTurn {
    shared: Arc<SharedData>,
    provider: ProviderKind,
    channel: ChannelId,
    current: Option<Arc<CancelToken>>,
    queued: Option<(MessageId, Arc<[MessageId]>)>,
    cwds: Vec<String>,
    #[cfg(unix)]
    key: Option<String>,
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
            .is_none_or(|session| self.owns_cached(session.session_id.as_deref()))
    }

    fn owns_cached(&self, cached: Option<&str>) -> bool {
        self.provider == ProviderKind::Antigravity || cached.is_none_or(|id| id == self.id)
    }

    async fn quiet(&self) -> bool {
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

    fn expiry_pool(&self) -> Result<&sqlx::PgPool, &'static str> {
        let pool = self.shared.pg_pool.as_ref();
        pool.ok_or("expired_session_row_unavailable")
    }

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
            return self.require_expired().await;
        };
        let record = match &row.record {
            HostedRecord::Known(record) if record.external().is_some() => {
                return Err(crate::services::session_host::EXTERNAL_OWNED);
            }
            HostedRecord::Known(record) => record,
            HostedRecord::Legacy => return self.require_expired().await,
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
        if self.provider == ProviderKind::Antigravity
            && record.state == HostedState::Bound
            && !super::session_idle_cleanup::agy_custody_settled(record, false).await
        {
            return Err("expired_herdr_not_closed");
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
        let proof = crate::services::session_host::registry::prove(row)
            .await
            .map_err(|_| "expired_herdr_end_unverified")?;
        if proof.ended {
            if herdr_terminate::execution_end((**record).clone()).await != ExecutionEnd::Ended {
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

    async fn unoccupied(
        &self,
        pool: &sqlx::PgPool,
        row: &crate::db::dispatched_sessions::hosted_execution::HostedObservation,
    ) -> bool {
        let Some(key) = row.session_key() else {
            return false;
        };
        self.hosted_selector_matches(pool, row).await
            && self.cached_selector_matches().await
            && idle_cleanup_session_is_unoccupied(pool, key).await
            && self.quiet().await
    }

    async fn forget_recorded_selector(
        &self,
        row: &crate::db::dispatched_sessions::hosted_execution::HostedObservation,
    ) -> Result<(), &'static str> {
        use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, HostedState};
        use crate::db::dispatched_sessions::provider_resume_fence::set_for_execution_pg;
        let HostedRecord::Known(record) = &row.record else {
            return Ok(());
        };
        let mut retired = record.clone();
        retired.state = HostedState::Retired;
        let pool = self.expiry_pool()?;
        match set_for_execution_pg(pool, row.session_id(), &retired, Some(&self.id)).await {
            Ok(true) => Ok(()),
            _ => Err("expired_session_row_changed"),
        }
    }

    #[cfg(windows)]
    async fn vacate_relay(
        &self,
        row: Option<&crate::db::dispatched_sessions::hosted_execution::HostedObservation>,
    ) -> Result<(), &'static str> {
        use super::session_idle_cleanup::{agy_custody_settled, agy_delivery_idle, end_agy_relay};
        use crate::db::dispatched_sessions::hosted_execution::{
            self, HostedCasOutcome, HostedRecord, HostedState,
        };
        use crate::services::agy_acp::IdleRelay;
        let Some(row) = row else {
            return self.require_expired().await;
        };
        let record = match &row.record {
            HostedRecord::Known(record) => record,
            HostedRecord::Legacy => return self.require_expired().await,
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
            || record.location.is_some()
        {
            return Err("expired_herdr_owner_changed");
        }
        let pool = self.expiry_pool()?;
        if !self.hosted_selector_matches(pool, row).await {
            return Err("expired_herdr_row_changed");
        }
        match record.state {
            HostedState::Retired => return self.require_expired().await,
            HostedState::Pending => return Err("expired_herdr_start_pending"),
            HostedState::Bound => {}
        }
        if !agy_custody_settled(record, false).await
            || !self.unoccupied(pool, row).await
            || !self.still_expired().await
            || !agy_delivery_idle(&self.shared, self.channel)
        {
            return Err("expired_herdr_not_closed");
        }
        match end_agy_relay(self.channel, record, (false, false)).await {
            Ok(IdleRelay::Sealed) => {}
            Ok(IdleRelay::Retiring) => return Err("expired_herdr_close_unfinished"),
            Ok(IdleRelay::Pending) | Err(_) => return Err("expired_herdr_not_closed"),
        }
        match hosted_execution::retire_pg(pool, row, owner, &record.execution_nonce).await {
            Ok(HostedCasOutcome::Written) => {
                crate::services::tui_prompt_dedupe::withhold_herdr_execution(
                    &self.logical,
                    Some(&record.execution_nonce),
                );
                Ok(())
            }
            _ => Err("expired_herdr_retirement_changed"),
        }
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

        if self.provider == ProviderKind::Antigravity {
            use super::session_idle_cleanup::{agy_delivery_idle, end_agy_relay};
            use crate::services::agy_acp::IdleRelay;
            if !self.unoccupied(pool, row).await
                || !self.still_expired().await
                || !agy_delivery_idle(&self.shared, self.channel)
            {
                return Err("expired_herdr_not_closed");
            }
            match end_agy_relay(self.channel, record, (false, false)).await {
                Ok(IdleRelay::Sealed) => {}
                Ok(IdleRelay::Retiring) => return Err("expired_herdr_close_unfinished"),
                Ok(IdleRelay::Pending) | Err(_) => return Err("expired_herdr_not_closed"),
            }
            return herdr_terminate::retire_confirmed(pool, row, record)
                .await
                .map_err(|_| "expired_herdr_retirement_changed");
        }
        let holds = async {
            matches!(
                crate::services::claude::herdr_turn::input_held(&record.execution_nonce),
                Ok(false)
            ) && self.unoccupied(pool, row).await
                && self
                    .expiry
                    .clone()
                    .bound_idle(record, self.provider.clone(), self.channel)
                    .await
                && self.unoccupied(pool, row).await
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
fn recorded_agy_endpoint(
    channel: ChannelId,
) -> Option<crate::services::herdr_launch::HerdrLaunchEndpoint> {
    let target = crate::services::tui_o::cutover::boot_snapshot()?.agy_target(channel.get())?;
    crate::services::turn_host::recorded_endpoint(channel.get(), target.logical_channel())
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
        let (logical, nonce) = (
            record.owner.logical_key.clone(),
            record.execution_nonce.clone(),
        );
        tokio::task::spawn_blocking(move || {
            recorded_idle(&provider, &self, (&logical, channel.get(), &nonce))
        })
        .await
        .unwrap_or(false)
    }
}

#[cfg(unix)]
fn recorded_idle(
    provider: &ProviderKind,
    expiry: &StoredExpiry,
    (logical, channel, nonce): (&str, u64, &str),
) -> bool {
    use crate::services::claude_tui::activity::{self, processes::Descendants};
    use crate::services::codex_tui::readiness::{self, Pane, Verdict};
    use crate::services::session_host::HostLiveness;
    let observe_source =
        || binding_context::current_transcript_pin(provider.as_str(), logical, channel, nonce);
    let Some((context, pin)) = observe_source() else {
        return false;
    };
    if !expiry.0.iter().any(|(probe, old)| {
        old.as_ref()
            .is_some_and(|old| probe.names_source(&pin, old))
    }) {
        return false;
    }
    let idle = match provider {
        ProviderKind::Claude => activity::recorded_idle(activity::RecordedBinding {
            context: &context,
            pin: &pin,
        }),
        ProviderKind::Codex => matches!(
            readiness::decide(
                Pane {
                    liveness: HostLiveness::Live,
                    nonce: Some(nonce.to_owned()),
                    floor: Some(context.created_at),
                    source: pin.path.clone(),
                    children: &|| Descendants::Unknown,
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
