use crate::services::session_host::{current_tmux_owner_marker, with_tmux_source_authority};
use std::path::{Path, PathBuf};

use poise::serenity_prelude::ChannelId;

use super::{SharedData, session_locator};
use crate::db::dispatched_sessions::{ProviderSessionIds, load_provider_session_ids_pg};
use crate::db::session_transcripts::{
    PreviousProviderSession, RecentContextBoundary, RecentContextBoundaryKind,
    record_recent_context_boundary,
};
use crate::services::provider::ProviderKind;
use crate::services::tui_prompt_dedupe::{binding_context, hosted_source};
use adk_engine::services::session_selector_validity::selected_provider_session;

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
    let boundary = RecentContextBoundary {
        kind: RecentContextBoundaryKind::ResumeFailed,
        previous_session,
    };
    if let Err(error) = record_recent_context_boundary(
        shared.pg_pool.as_ref(),
        &channel.get().to_string(),
        &boundary,
    )
    .await
    {
        tracing::warn!(%channel, %error, "could not persist resume failure boundary");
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
        .and_then(super::session_identity::SessionIdentity::parse);
    if ids
        .as_ref()
        .and_then(|ids| ids.channel_id.as_deref())
        .is_some_and(|stored| stored != channel.get().to_string())
        || identity.as_ref().is_some_and(|owner| {
            owner
                .token_hash
                .as_deref()
                .is_some_and(|hash| hash != shared.token_hash)
                || owner
                    .provider_from_key
                    .as_deref()
                    .is_some_and(|name| name != provider.as_str())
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
