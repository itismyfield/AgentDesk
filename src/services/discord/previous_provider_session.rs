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
    let ids = row.provider_session_ids(pool).await?;
    capture(
        provider,
        channel,
        ids,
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
    tokio::task::spawn_blocking(move || {
        let context = logical.as_deref().and_then(|logical| {
            execution_context(&provider, channel, logical, execution_nonce.as_deref())
        });
        let root = context
            .as_ref()
            .and_then(|context| context.provider_root.as_deref());
        let id = stored
            .as_ref()
            .filter(|_| !prefer_selected)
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
