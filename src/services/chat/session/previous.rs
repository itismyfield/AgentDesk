use crate::domain::provider::{ProviderKind, SessionFile};
use crate::services::session_host::{current_tmux_owner_marker, with_tmux_source_authority};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::domain::ids::ChannelId;

use super::session_canonical_identity::lookup_hosted;
use crate::db::dispatched_sessions::hosted_execution::{HostedLookup, HostedObservation};

pub async fn canonical_lookup(
    pool: &sqlx::PgPool,
    token_hash: &str,
    provider: &ProviderKind,
    channel: ChannelId,
) -> HostedLookup {
    let channel = channel.get().to_string();
    lookup_hosted(pool, token_hash, provider.as_str(), &channel).await
}

use super::{SharedData, session_identity::SessionIdentity, session_locator};
use crate::db::dispatched_sessions::{ProviderSessionIds, load_provider_session_ids_pg};
use crate::db::session_transcripts::{
    PreviousProviderSession, RecentContextBoundary, RecentContextBoundaryKind,
    record_recent_context_boundary,
};
use crate::services::agy_acp::session_files;
use crate::services::provider::CancelToken;
use crate::services::session_host::surface_policy::uses_relay;
use crate::services::tui_prompt_dedupe::{binding_context, hosted_source};
#[cfg(unix)]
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
    let (ids, identity, owned) = stored_selector(shared, provider, channel, key.as_deref()).await?;
    if !owned {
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

async fn stored_selector(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    key: Option<&str>,
) -> Result<(Option<ProviderSessionIds>, Option<SessionIdentity>, bool), String> {
    let ids = match (shared.pg_pool.as_ref(), key) {
        (Some(pool), Some(key)) => {
            load_provider_session_ids_pg(pool, key, Some(provider.as_str())).await?
        }
        _ => None,
    };
    let resolved = ids.as_ref().map(|ids| ids.resolved_session_key.as_str());
    let identity = resolved.or(key).and_then(SessionIdentity::parse);
    let owned = ids
        .as_ref()
        .and_then(|ids| ids.channel_id.as_deref())
        .is_none_or(|owner| owner == channel.get().to_string())
        && identity.as_ref().is_none_or(|owner| {
            session_locator::matches_namespace(owner, &shared.token_hash, provider)
        });
    Ok((ids, identity, owned))
}

pub(super) async fn project_profile(
    pool: &sqlx::PgPool,
    token_hash: &str,
    provider: &ProviderKind,
    channel: ChannelId,
    recorded: Option<String>,
) -> Option<String> {
    if recorded.is_some() {
        return recorded;
    }
    let previous = previous_profile(pool, token_hash, provider, channel).await;
    if *provider == ProviderKind::Claude {
        super::org_schema::legacy_claude_profile(previous)
    } else {
        previous
    }
}

async fn previous_profile(
    pool: &sqlx::PgPool,
    token_hash: &str,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Option<String> {
    use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, resume_plan};
    let HostedLookup::Found(row) = canonical_lookup(pool, token_hash, provider, channel).await
    else {
        return None;
    };
    let HostedRecord::Known(record) = &row.record else {
        return None;
    };
    let owner = &record.owner;
    if owner.channel_id != channel.get().to_string() || owner.provider != provider.as_str() {
        return None;
    }
    let resume = resume_plan::load_operator_target_pg(pool, &row)
        .await
        .ok()?;
    if let Some(resume) = resume {
        return Some(resume.target.profile);
    }
    let nonce = record.execution_nonce.clone();
    let auth = resume_plan::operator_profile_pg(pool, row.session_id(), &nonce);
    if let Some((profile, _)) = auth.await.ok()? {
        return Some(profile);
    }
    let logical = owner.logical_key.clone();
    match provider {
        ProviderKind::Claude => {
            let id = row
                .provider_session_ids(pool)
                .await
                .ok()??
                .raw_provider_session_id?;
            tokio::task::spawn_blocking(move || {
                crate::services::tmux_common::claude_session_auth(&logical, &id).ok()?
            })
            .await
            .ok()?
        }
        ProviderKind::Codex => tokio::task::spawn_blocking(move || {
            let context =
                execution_context(&ProviderKind::Codex, channel, &logical, Some(&nonce)).ok()??;
            adk_runtime::services::provider_auth_profile::codex_profile_for_sessions(
                context.provider_root.as_deref()?,
            )
        })
        .await
        .ok()?,
        _ => None,
    }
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
            _ if uses_relay(&provider, channel.get()) => {
                channel_transcript(&provider, channel.get(), id, cwd)
            }
            Ok(Some(_)) => pinned
                .as_ref()
                .and_then(|binding| matching_transcript(&provider, id, &binding.source.path, root)),
            Ok(None)
                if logical
                    .as_deref()
                    .is_none_or(|name| default_account(&provider, name, id)) =>
            {
                find_transcript(&provider, id, cwd, None)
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

pub fn channel_transcript(
    provider: &ProviderKind,
    channel: u64,
    id: &str,
    cwd: Option<&Path>,
) -> Option<PathBuf> {
    let homes = super::org_schema::launch_homes(provider.clone(), Some(channel), "");
    let homes = homes.unwrap_or_else(|_| vec![None]);
    let mut homes = homes.iter().map(Option::as_deref);
    homes.find_map(|home| find_transcript(provider, id, cwd, home))
}

fn find_transcript(
    provider: &ProviderKind,
    id: &str,
    cwd: Option<&Path>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    use crate::services::codex_tui::rollout_tail;
    uuid::Uuid::parse_str(id).ok()?;
    let (path, folder) = match provider.session_feature(|f| f.transcript).ok()? {
        SessionFile::Projects => {
            use crate::services::claude_tui::transcript_tail::claude_transcript_path;
            (claude_transcript_path(cwd?, id, home).ok()?, "projects")
        }
        SessionFile::Rollouts => {
            let home = home.map(Path::to_owned);
            let root = home
                .or_else(rollout_tail::default_codex_home)?
                .join("sessions");
            let path = rollout_tail::find_rollout_by_session_id_under(&root, id)?;
            (path, "sessions")
        }
        SessionFile::Conversations => (session_files::transcript_path(&agy_profile()?, id)?, ""),
    };
    let root = home.map(|home| home.join(folder));
    matching_transcript(provider, id, &path, root.as_deref())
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
        SessionFile::Conversations => agy_profile(),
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
        SessionFile::Conversations => session_files::is_transcript(&path, id),
    };
    matches.then_some(path)
}

pub const EXPIRED: &str = "expired_provider_session";

pub struct IdleScan<'a> {
    pub shared: &'a Arc<SharedData>,
    pub boot: std::time::SystemTime,
}

impl IdleScan<'_> {
    pub async fn repeat(&self) {
        loop {
            let wait = if self.run().await { 30 } else { 1 };
            tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
        }
    }

    pub async fn run(&self) -> bool {
        let shared = self.shared;
        use crate::services::agy_acp::dialect::Dialect;
        use std::sync::atomic::Ordering;
        let Some(dialect) = Dialect::named(shared.provider.as_str()) else {
            return true;
        };
        if !shared.restart.reconcile_done.load(Ordering::Acquire) {
            return false;
        }
        let (Some(pool), Some(node), Some(root)) = (
            shared.pg_pool.as_ref(),
            crate::config::session_hosts::local_node(),
            crate::config::runtime_root(),
        ) else {
            return true;
        };
        if !crate::services::chat::agy_delivery::idle_scan_complete(&root) {
            return false;
        }

        super::session_idle_cleanup::cleanup_idle_agy(shared, dialect, pool, &node, &root).await;
        self.expire_idle_conversations(pool, &node).await;
        true
    }

    pub(super) async fn expire_idle_conversations(&self, pool: &sqlx::PgPool, node: &str) {
        let shared = self.shared;
        use crate::db::dispatched_sessions::hosted_execution::http_force::idle_conversations;
        use crate::services::session_host::surface_policy::{
            Relation, known_thread_parent, relation,
        };
        use crate::services::turn_host::ExecutionMode;
        let provider = &shared.provider;
        let rows = idle_conversations(pool, &shared.token_hash, provider.as_str(), node).await;
        let rows = match rows {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(%error, "idle conversations unavailable");
                return;
            }
        };
        let cutoff = self
            .boot
            .checked_sub(crate::config::session_idle().new_session_after())
            .unwrap_or(std::time::UNIX_EPOCH);
        for (raw, key, cwd) in rows {
            let Ok(id) = raw.parse::<std::num::NonZeroU64>() else {
                continue;
            };
            let channel = ChannelId::from(id);
            if relation(id.get()) != Relation::NotChild
                || known_thread_parent(channel).is_some()
                || !super::session_idle_cleanup::inputs_idle(shared, channel, None).await
            {
                continue;
            }
            let _completion = super::input::SessionTransitionCompletion::new(shared, channel);
            let Ok(guard) = shared
                .session_transition_locks
                .lock(channel)
                .try_lock_owned()
            else {
                continue;
            };
            if shared.reset_pending(channel).await.unwrap_or(true) {
                continue;
            }
            let logical = super::session_identity::tmux_name_from_session_key(&key);
            let target = ExpiryTarget {
                mode: ExecutionMode::for_request(provider, id.get(), logical.as_deref()),
                key: Some(&key),
                logical: logical.as_deref(),
                cwd: &cwd,
                transition: &guard,
                current: None,
                cutoff: Some(cutoff),
                notice: &mut false,
            };
            let selection = (&mut None, &mut false, &mut "");
            if let Err(error) =
                expire_before_resume(shared, provider, channel, target, selection).await
            {
                tracing::debug!(%channel, error, "idle conversation retained");
            }
        }
    }
}

pub struct ExpiryTarget<'a> {
    pub mode: crate::services::turn_host::ExecutionMode,
    pub cwd: &'a str,
    pub key: Option<&'a str>,
    pub logical: Option<&'a str>,
    pub transition: &'a tokio::sync::OwnedMutexGuard<()>,
    pub current: Option<&'a Arc<CancelToken>>,
    pub cutoff: Option<std::time::SystemTime>,
    pub notice: &'a mut bool,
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
    let relayed = uses_relay(provider, channel.get());
    let recorded_logical = target
        .key
        .filter(|_| relayed)
        .and_then(super::session_identity::tmux_name_from_session_key);
    let Some(logical) = target.logical.or(recorded_logical.as_deref()) else {
        return Ok(false);
    };
    #[cfg(unix)]
    if !matches!(
        super::external_sessions::external_owned(shared, channel).await,
        Ok(false)
    ) {
        return Ok(false);
    }
    let pool = shared.pg_pool.as_ref();
    let Ok((stored, _, owned)) = stored_selector(shared, provider, channel, target.key).await
    else {
        return Ok(false);
    };
    let stored = stored.filter(|ids| {
        let token = ids.discord_token_hash.as_deref();
        owned && token.is_none_or(|token| token == shared.token_hash)
    });
    let stored_id = stored
        .as_ref()
        .and_then(|ids| selected_provider_session(Some(provider.as_str()), ids, None));
    let cached_id = session_id.as_deref();
    let selected = if relayed {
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
    if target.cutoff.is_some_and(|cutoff| {
        expiry
            .0
            .iter()
            .filter_map(|(_, old)| old.as_ref())
            .all(|old| old.modified() < cutoff)
    }) {
        return Ok(false);
    }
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
        scheduled: target.cutoff.is_some(),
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
    let host = crate::services::turn_host::for_observation_in_mode(
        pool,
        provider,
        channel.get(),
        target.key,
        target.mode,
    );
    let recorded = match pool.filter(|_| relayed) {
        Some(pool) => match canonical_lookup(pool, &shared.token_hash, provider, channel).await {
            HostedLookup::Found(row) => Some(row),
            HostedLookup::Missing => None,
            HostedLookup::Unknown(_) | HostedLookup::Conflict(_) => return Ok(false),
        },
        None => None,
    };
    #[cfg(unix)]
    let recorded = {
        use crate::services::turn_host::TurnHost;
        let host = if relayed { None } else { Some(host.await) };
        let (vacated, row) = match &host {
            None => (
                turn.vacate_hosted(
                    recorded.as_ref(),
                    recorded_relay_endpoint(channel, provider).as_ref(),
                    target.transition,
                )
                .await,
                recorded.as_ref(),
            ),
            Some(TurnHost::NonTerminal) => (turn.require_expired().await, None),
            Some(TurnHost::Hosted(plan)) => (
                turn.vacate_hosted(plan.row.as_ref(), Some(&plan.endpoint), target.transition)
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
                    super::session_termination::retired_recovery::current(pool, row)
                        .await
                        .is_ok()
                        && turn.hosted_selector_matches(pool, row).await
                }
                _ => match turn.key.as_deref() {
                    Some(key) => turn.legacy_selector_matches(pool, key).await,
                    None => false,
                },
            };
            if !same_owner || !turn.cached_selector_matches().await {
                return Err("expired_session_owner_or_selector_changed");
            }
            tracing::warn!(%channel, reason = why, "skipping automatic expiry; retaining current session");
            return Ok(false);
        }
        row.cloned()
    };
    #[cfg(not(unix))]
    {
        use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, HostedState};
        let ended = |row: &HostedObservation| match &row.record {
            HostedRecord::Known(record) => record.state == HostedState::Retired,
            HostedRecord::Legacy => true,
            HostedRecord::Unknown(_) => false,
        };
        if !recorded.as_ref().is_none_or(ended) {
            return Ok(false);
        }
        use crate::services::turn_host::TurnHost;
        if (!relayed && !matches!(host.await, TurnHost::NonTerminal)) || !turn.still_expired().await
        {
            return Err("expired_session_host_unverified");
        }
    }
    if !turn.cached_selector_matches().await || !turn.quiet().await {
        return Err("expired_session_selector_changed");
    }
    let previous = PreviousProviderSession {
        provider: provider.as_str().to_owned(),
        session_id: turn.id.clone(),
        path: turn.expiry.transcript(),
    };
    let confirmed = if let Some(row) = &recorded {
        turn.forget_recorded_selector(row, &previous).await?
    } else {
        false
    };
    if turn.scheduled && !confirmed {
        return Ok(false);
    }
    if confirmed {
        #[cfg(unix)]
        if let Some(host) = crate::services::session_host::thread_host::switching(channel.get()) {
            crate::services::session_host::terminal_switch::forget_cached_conversation(
                channel.get(),
                host,
            );
        }
    } else if pool.is_some() {
        #[cfg(unix)]
        crate::services::session_host::terminal_switch::forget_conversation(
            turn.expiry_pool()?,
            channel.get(),
        )
        .await
        .map_err(|_| "expired_session_move_unsaved")?;
        record_boundary(
            shared,
            channel,
            RecentContextBoundaryKind::ContextSevered,
            Some(previous),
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
    shared.archive_replaced_session(provider, channel, (Some(&turn.id), None));
    *session_id = None;
    *memento_context_loaded = false;
    *reason = EXPIRED;
    drop(core);
    if confirmed && let Some(bot) = super::outbound::bot_http::bot(&shared.http) {
        *target.notice = super::session_idle_cleanup::announce(bot, channel).await;
    }
    Ok(true)
}

#[cfg(unix)]
fn retained_expiry_reason(reason: &'static str) -> Option<&'static str> {
    Some(match reason {
        "expired_hosted_not_closed" => "live_pane_retained",
        "expired_hosted_termination_disabled" => "termination_disabled",
        "expired_hosted_evidence_changed" => "source_or_input_changed",
        "expired_hosted_start_pending" => "start_pending",
        "expired_hosted_location_unavailable" => "endpoint_unavailable",
        _ => return None,
    })
}

#[derive(Clone)]
struct ExpiryTurn {
    shared: Arc<SharedData>,
    provider: ProviderKind,
    channel: ChannelId,
    current: Option<Arc<CancelToken>>,
    scheduled: bool,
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
            .is_none_or(|session| self.owns_cached(session.session_id.as_deref()))
    }

    fn owns_cached(&self, cached: Option<&str>) -> bool {
        uses_relay(&self.provider, self.channel.get()) || cached.is_none_or(|id| id == self.id)
    }

    async fn quiet(&self) -> bool {
        if self.scheduled
            && (!super::session_idle_cleanup::inputs_idle(&self.shared, self.channel, None).await
                || super::mailbox_probe::settlement_holds_turn_or_unreadable(
                    &self.shared,
                    self.channel,
                )
                .await)
        {
            return false;
        }
        let Some(mailbox) = self.shared.mailbox_peek(self.channel) else {
            return self.current.is_none();
        };
        let Ok(snapshot) = mailbox.try_snapshot().await else {
            return false;
        };
        Self::quiet_input(&snapshot, self.current.as_ref())
    }

    fn quiet_input(
        snapshot: &super::ChannelMailboxSnapshot,
        current: Option<&Arc<CancelToken>>,
    ) -> bool {
        match (snapshot.cancel_token.as_ref(), current) {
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
    async fn legacy_selector_matches(&self, pool: &sqlx::PgPool, key: &str) -> bool {
        use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, HostedState};
        let (shared, provider) = (&self.shared, &self.provider);
        let lookup = canonical_lookup(pool, &shared.token_hash, provider, self.channel).await;
        let HostedLookup::Found(row) = lookup else {
            return false;
        };
        match &row.record {
            HostedRecord::Legacy => {}
            HostedRecord::Known(record) if record.state == HostedState::Retired => {}
            _ => return false,
        }
        let stored = stored_selector(shared, provider, self.channel, Some(key)).await;
        matches!(stored, Ok((Some(ids), ..))
            if row.session_key() == Some(ids.resolved_session_key.as_str())
                && self.selector_matches(&ids, true))
    }

    fn expiry_pool(&self) -> Result<&sqlx::PgPool, &'static str> {
        let pool = self.shared.pg_pool.as_ref();
        pool.ok_or("expired_session_row_unavailable")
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
    async fn vacate_hosted(
        &self,
        row: Option<&crate::db::dispatched_sessions::hosted_execution::HostedObservation>,
        endpoint: Option<&crate::services::hosted_launch::HostedLaunchEndpoint>,
        lease: &tokio::sync::OwnedMutexGuard<()>,
    ) -> Result<(), &'static str> {
        use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, HostedState};
        use crate::services::chat::session_termination::{self, ExecutionEnd, retired_recovery};
        use crate::services::session_host::registry;
        let Some(row) = row else {
            return self.require_expired().await;
        };
        let record = match &row.record {
            HostedRecord::Known(record) if record.external().is_some() => {
                return Err(crate::services::session_host::EXTERNAL_OWNED);
            }
            HostedRecord::Known(record) => record,
            HostedRecord::Legacy => return self.require_expired().await,
            HostedRecord::Unknown(_) => return Err("expired_hosted_row_unverified"),
        };
        let owner = &record.owner;
        let root = crate::config::runtime_root().ok_or("expired_hosted_root_unavailable")?;
        if owner.provider != self.provider.as_str()
            || owner.channel_id != self.channel.get().to_string()
            || owner.discord_token_hash != self.shared.token_hash
            || owner.logical_key != self.logical
            || std::path::Path::new(&owner.runtime_root) != root
            || crate::config::session_hosts::local_node().as_deref()
                != Some(owner.owner_node.as_str())
            || endpoint.is_some_and(|at| owner.owner_node != at.execution_node)
        {
            return Err("expired_hosted_owner_changed");
        }
        let pool = self.expiry_pool()?;
        if retired_recovery::current(pool, row).await.is_err()
            || !self.hosted_selector_matches(pool, row).await
        {
            return Err("expired_hosted_row_changed");
        }
        if record.is_recorded()
            && record.state == HostedState::Bound
            && !super::session_idle_cleanup::agy_custody_settled(record, false).await
        {
            return Err("expired_hosted_not_closed");
        }
        match record.state {
            HostedState::Retired => {
                if !matches!(
                    crate::services::claude::hosted_turn::input_held(&record.execution_nonce),
                    Ok(false)
                ) {
                    return Err("expired_hosted_retirement_held");
                }
                return self.require_expired().await;
            }
            HostedState::Pending => return Err("expired_hosted_start_pending"),
            HostedState::Bound => {}
        }
        if record.direct && record.location.is_none() && record.is_recorded() {
            return self.close_live_hosted(pool, row, record, lease).await;
        }
        let (Some(at), Some(endpoint)) = (record.location.as_ref(), endpoint) else {
            return Err("expired_hosted_location_unavailable");
        };
        if at.execution_node != endpoint.execution_node
            || at.endpoint_config_key != endpoint.config_key
            || at.socket_addr != endpoint.socket_addr
            || at.named_session != endpoint.session_name
        {
            return Err("expired_hosted_endpoint_changed");
        }
        if !self.still_expired().await || !self.quiet().await {
            return Err("expired_hosted_evidence_changed");
        }
        let proof = registry::prove(row)
            .await
            .map_err(|_| "expired_hosted_end_unverified")?;
        if proof.ended {
            if session_termination::execution_end((**record).clone()).await != ExecutionEnd::Ended {
                return Err("expired_hosted_end_unverified");
            }
            if !self.cached_selector_matches().await
                || !self.hosted_selector_matches(pool, row).await
                || !self.quiet().await
                || !self.still_expired().await
            {
                return Err("expired_hosted_evidence_changed");
            }
            let retired = registry::retire_proven(pool, row, record, &proof)
                .await
                .map_err(|_| "expired_hosted_retirement_changed")?;
            if retired.hold != crate::services::claude::hosted_turn::HoldRelease::Released {
                return Err("expired_hosted_retirement_held");
            }
            crate::services::tui_prompt_dedupe::withhold_hosted_execution(
                &self.logical,
                Some(&record.execution_nonce),
            );
            return Ok(());
        }

        self.close_live_hosted(pool, row, record, lease).await
    }

    #[cfg(unix)]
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
        previous: &PreviousProviderSession,
    ) -> Result<bool, &'static str> {
        use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, HostedState};
        let HostedRecord::Known(record) = &row.record else {
            return Ok(false);
        };
        let pool = self.expiry_pool()?;
        let current = if record.state == HostedState::Retired {
            row.clone()
        } else {
            HostedObservation::retired_pg(pool, row.session_id(), record)
                .await
                .ok_or("expired_hosted_row_changed")?
        };
        match current
            .set_resume_fence_pg(pool, Some((previous, self.scheduled)))
            .await
        {
            Ok(true) => Ok(true),
            _ => Err("expired_hosted_row_changed"),
        }
    }

    #[cfg(unix)]
    async fn close_live_hosted(
        &self,
        pool: &sqlx::PgPool,
        row: &crate::db::dispatched_sessions::hosted_execution::HostedObservation,
        record: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
        lease: &tokio::sync::OwnedMutexGuard<()>,
    ) -> Result<(), &'static str> {
        use crate::services::chat::session_termination;

        if record.is_recorded() {
            use super::session_idle_cleanup::{agy_delivery_idle, end_agy_relay};
            use crate::services::agy_acp::IdleRelay;
            if !self.unoccupied(pool, row).await
                || !self.still_expired().await
                || !agy_delivery_idle(&self.shared, self.channel, false)
            {
                return Err("expired_hosted_not_closed");
            }
            if record.direct {
                use super::session_idle_cleanup::{MovePhase, move_relay};
                move_relay(record, false, MovePhase::Release)
                    .await
                    .map_err(|why| {
                        if why == "retiring" {
                            "expired_hosted_close_unfinished"
                        } else {
                            "expired_hosted_not_closed"
                        }
                    })?;
            } else {
                match end_agy_relay(record, false).await {
                    Ok(IdleRelay::Sealed) => {}
                    Ok(IdleRelay::Retiring) => return Err("expired_hosted_close_unfinished"),
                    Ok(IdleRelay::Pending) | Err(_) => return Err("expired_hosted_not_closed"),
                }
            }
            return session_termination::retire_confirmed(pool, row, record)
                .await
                .map_err(|_| "expired_hosted_retirement_changed");
        }
        let holds = async {
            matches!(
                crate::services::claude::hosted_turn::input_held(&record.execution_nonce),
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
        session_termination::retired_recovery::close_expired_bound(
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
fn recorded_relay_endpoint(
    channel: ChannelId,
    provider: &ProviderKind,
) -> Option<crate::services::hosted_launch::HostedLaunchEndpoint> {
    use crate::services::session_host::thread_host::RecordedSeat;
    let target = crate::services::tui_o::cutover::boot_snapshot()?.relay_target(channel.get())?;
    match crate::services::turn_host::recorded_seat(
        channel.get(),
        target.logical_channel(),
        provider.as_str(),
    )? {
        RecordedSeat::Core(endpoint) => Some(crate::services::turn_host::launch_endpoint(endpoint)),
        RecordedSeat::Direct => None,
    }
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
#[path = "../input/start/intake_turn/session_preparation/expiry_tests.rs"]
mod expiry_tests;
