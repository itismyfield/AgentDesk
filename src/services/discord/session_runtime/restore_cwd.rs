use super::worktree::{is_managed_worktree_path, restored_worktree_belongs_to_parent};
use super::*;
use crate::services::discord::session_locator::{before_deadline, candidates_pg};
use crate::services::discord::shared_state::selector_cwd::SelectorSource;
use adk_engine::services::session_selector_validity::selected_provider_session;
use std::time::Instant;

pub fn session_path_is_usable(current_path: &str) -> bool {
    std::path::Path::new(current_path).is_dir()
}

pub fn select_restored_session_path(
    configured_path: Option<String>,
    db_cwd: Option<String>,
    yaml_path: Option<String>,
    db_cwd_is_reusable_worktree: bool,
) -> Option<String> {
    if db_cwd_is_reusable_worktree
        && let Some(worktree) = db_cwd.as_ref().filter(|path| session_path_is_usable(path))
    {
        return Some(worktree.clone());
    }

    configured_path
        .filter(|path| session_path_is_usable(path))
        .or_else(|| db_cwd.filter(|path| session_path_is_usable(path)))
        .or_else(|| yaml_path.filter(|path| session_path_is_usable(path)))
}

pub fn db_cwd_is_reusable_worktree(configured_path: Option<&str>, db_cwd: Option<&str>) -> bool {
    match (configured_path, db_cwd) {
        (Some(parent), Some(cwd)) => {
            is_managed_worktree_path(cwd) && restored_worktree_belongs_to_parent(parent, cwd)
        }
        _ => false,
    }
}

pub(super) fn reconcile_recovery_cwd(
    db_cwd: Option<&str>,
    tmux_cwd: Option<&str>,
    tmux_cwd_is_managed: bool,
    tmux_cwd_is_usable: bool,
) -> Option<String> {
    let tmux_cwd = tmux_cwd?.trim();
    if tmux_cwd.is_empty() || !tmux_cwd_is_managed || !tmux_cwd_is_usable {
        return None;
    }
    if db_cwd.map(str::trim) == Some(tmux_cwd) {
        return None;
    }
    Some(tmux_cwd.to_string())
}

async fn resolve_cwd_for_session_key(
    pool: &sqlx::PgPool,
    session_key: &str,
    channel_id: &str,
) -> Result<Option<RestoredCwd>, String> {
    let scoped = sqlx::query_scalar::<_, Option<String>>(
        "SELECT cwd FROM sessions \
         WHERE session_key = $1 AND channel_id = $2 LIMIT 1",
    )
    .bind(session_key)
    .bind(channel_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| format!("load session cwd {session_key}: {error}"))?;
    if let Some(cwd) = scoped {
        return Ok(Some(RestoredCwd {
            path: cwd.unwrap_or_default(),
            channel_scoped: true,
        }));
    }

    let rows = sqlx::query_as::<_, (Option<String>, Option<String>)>(
        "SELECT cwd, channel_id FROM sessions WHERE session_key = $1",
    )
    .bind(session_key)
    .fetch_all(pool)
    .await
    .map_err(|error| format!("load legacy session cwd {session_key}: {error}"))?;

    if rows.len() == 1 {
        let (cwd, row_channel_id) = &rows[0];
        if row_channel_id.is_none()
            && let Some(path) = cwd.clone().filter(|p| !p.is_empty())
        {
            tracing::info!(
                "  ↻ #3216 legacy NULL-channel_id fallback: reusing cwd {} for \
                 session_key={} (channel_id={}); row will self-heal on next heartbeat",
                path,
                session_key,
                channel_id
            );
            return Ok(Some(RestoredCwd {
                path,
                channel_scoped: false,
            }));
        }
    }
    Ok(None)
}

#[derive(Debug, Clone)]
pub struct RestoredCwd {
    pub path: String,
    pub channel_scoped: bool,
}

pub(super) async fn cwd_keys(
    pool: &sqlx::PgPool,
    token_hash: &str,
    provider: &ProviderKind,
    channel_name: &str,
    channel_id: u64,
    deadline: Option<Instant>,
) -> Option<[String; 2]> {
    let tmux_name = provider.build_tmux_session_name(channel_name);
    let raw = crate::services::discord::adk_session::build_session_key_candidates(
        token_hash, provider, &tmux_name,
    );
    before_deadline(
        deadline,
        candidates_pg(pool, token_hash, provider, raw, Some(channel_id)),
    )
    .await?
    .ok()
}

async fn find_cwd(
    pool: &sqlx::PgPool,
    token_hash: &str,
    provider: &ProviderKind,
    channel_name: &str,
    channel_id: u64,
    deadline: Option<Instant>,
    require_path: bool,
) -> Option<RestoredCwd> {
    let keys = cwd_keys(
        pool,
        token_hash,
        provider,
        channel_name,
        channel_id,
        deadline,
    )
    .await?;
    let channel = channel_id.to_string();
    for key in keys {
        let query = resolve_cwd_for_session_key(pool, &key, &channel);
        if let Some(restored) = before_deadline(deadline, query).await?.ok()?
            && (!require_path || !restored.path.is_empty())
        {
            return Some(restored);
        }
    }
    None
}

pub async fn restore_session_cwd_from_db(
    pg_pool: Option<&sqlx::PgPool>,
    token_hash: &str,
    provider: &ProviderKind,
    channel_name: &str,
    channel_id: u64,
    deadline: Option<Instant>,
) -> Option<RestoredCwd> {
    find_cwd(
        pg_pool?,
        token_hash,
        provider,
        channel_name,
        channel_id,
        deadline,
        false,
    )
    .await
}

pub async fn persist_session_cwd_to_db(
    shared: &SharedData,
    provider: &ProviderKind,
    session_key: &str,
    channel: ChannelId,
    cwd: &str,
    deadline: Option<Instant>,
) -> bool {
    use crate::db::dispatched_sessions::load_provider_session_ids_pg;
    let Some(pool) = shared.pg_pool.as_ref() else {
        return false;
    };
    let Some(Ok(Some(ids))) = before_deadline(
        deadline,
        load_provider_session_ids_pg(pool, session_key, Some(provider.as_str())),
    )
    .await
    else {
        return false;
    };
    let channel_text = channel.get().to_string();
    if ids
        .channel_id
        .as_deref()
        .is_some_and(|id| id != channel_text)
    {
        return false;
    }
    if ids.cwd.as_deref() == Some(cwd) && ids.channel_id.is_some() {
        return true;
    }
    save_cwd_with_source(shared, provider, channel, &ids, deadline, sqlx::query(
        "UPDATE sessions SET cwd = $1, channel_id = $2
         WHERE session_key = $3 AND (channel_id = $2 OR channel_id IS NULL) AND provider = $4
           AND cwd IS NOT DISTINCT FROM $5
           AND claude_session_id IS NOT DISTINCT FROM $6 AND raw_provider_session_id IS NOT DISTINCT FROM $7",
    )
    .bind(cwd).bind(channel_text).bind(&ids.resolved_session_key).bind(provider.as_str()).bind(&ids.cwd)
    .bind(&ids.claude_session_id).bind(&ids.raw_provider_session_id).execute(pool)).await
}

async fn finish_cwd_update(
    deadline: Option<Instant>,
    update: impl Future<Output = Result<sqlx::postgres::PgQueryResult, sqlx::Error>>,
) -> bool {
    match before_deadline(deadline, update).await {
        Some(Ok(result)) => result.rows_affected() == 1,
        Some(Err(error)) => {
            tracing::warn!(%error, "session cwd persistence failed");
            false
        }
        None => false,
    }
}

pub(in crate::services::discord) async fn prior_selector_cwd(
    shared: &SharedData,
    channel: ChannelId,
    provider: &ProviderKind,
    row_key: &str,
    selector: &str,
) -> Option<String> {
    let slot = Arc::clone(shared.prior_selector_cwds.slots.get(&channel)?.value());
    slot.lock()
        .await
        .as_ref()
        .filter(|old| old.matches(row_key, provider, selector))
        .map(|old| old.cwd.clone())
}

async fn save_cwd_with_source(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    ids: &crate::db::dispatched_sessions::ProviderSessionIds,
    deadline: Option<Instant>,
    update: impl Future<Output = Result<sqlx::postgres::PgQueryResult, sqlx::Error>>,
) -> bool {
    let selector = selected_provider_session(Some(provider.as_str()), ids, None);
    let Some((cwd, selector)) = ids.cwd.as_deref().zip(selector) else {
        return finish_cwd_update(deadline, update).await;
    };
    let slots = &shared.prior_selector_cwds.slots;
    let slot = {
        let Some(core) = before_deadline(deadline, shared.core.lock()).await else {
            return false;
        };
        slots.retain(|key, slot| {
            *key == channel || Arc::strong_count(slot) > 1 || core.sessions.contains_key(key)
        });
        Arc::clone(slots.entry(channel).or_default().value())
    };
    let Some(mut old) = before_deadline(deadline, slot.lock()).await else {
        return false;
    };
    if !finish_cwd_update(deadline, update).await {
        return false;
    }
    if old
        .as_ref()
        .is_none_or(|old| !old.matches(&ids.resolved_session_key, provider, selector))
    {
        *old = Some(SelectorSource {
            key: ids.resolved_session_key.clone(),
            provider: provider.as_str().to_owned(),
            selector: selector.to_owned(),
            cwd: cwd.to_owned(),
        });
    }
    true
}

pub(super) async fn restore_hosted_cwd(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    db_cwd: Option<&str>,
    current_path: Option<&str>,
    configured_path: Option<&str>,
    deadline: Option<Instant>,
) -> Result<Option<String>, ()> {
    use crate::db::dispatched_session_canonical_identity::{
        CanonicalSessionIdentity, SessionIdentityKind,
    };
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedLookupKey, HostedRecord, HostedState, load_hosted_execution_pg,
    };

    let Some(pool) = shared.pg_pool.as_ref() else {
        return Ok(None);
    };
    let channel_key = channel;
    let channel = channel.get().to_string();
    let lookup = HostedLookupKey::Canonical {
        provider: provider.as_str(),
        identity: CanonicalSessionIdentity {
            kind: SessionIdentityKind::DiscordChannel,
            discord_token_hash: &shared.token_hash,
            channel_id: &channel,
        },
    };
    let row = match before_deadline(deadline, load_hosted_execution_pg(pool, lookup)).await {
        Some(HostedLookup::Found(row)) => row,
        Some(HostedLookup::Missing) => return Ok(None),
        _ => return Err(()),
    };
    let record = match &row.record {
        HostedRecord::Legacy => return Ok(None),
        HostedRecord::Known(record) if record.state == HostedState::Bound => record,
        _ => return Err(()),
    };
    let local_node = crate::config::session_hosts::local_node().ok_or(())?;
    if record.owner.owner_node != local_node
        || record
            .location
            .as_ref()
            .is_none_or(|location| location.execution_node != local_node)
    {
        return Err(());
    }

    let ids = before_deadline(deadline, row.provider_session_ids(pool))
        .await
        .ok_or(())?
        .map_err(|_| ())?
        .ok_or(())?;
    if db_cwd.is_some() && db_cwd != ids.cwd.as_deref() {
        return Err(());
    }
    let observed_cwd = ids.cwd.as_deref();
    let expected = serde_json::to_value(record).map_err(|_| ())?;
    let execution = crate::services::session_host::registry::recorded(record);
    let probe = tokio::task::spawn_blocking(move || {
        execution.working_dir()?.into_os_string().into_string().ok()
    });
    let live = before_deadline(deadline, probe)
        .await
        .ok_or(())?
        .map_err(|_| ())?
        .ok_or(())?;
    if current_path.is_some() && current_path != observed_cwd && current_path != Some(live.as_str())
    {
        return Err(());
    }
    if observed_cwd == Some(live.as_str()) {
        return Err(());
    }
    let path = reconcile_recovery_cwd(
        observed_cwd,
        Some(&live),
        is_managed_worktree_path(&live)
            && configured_path
                .is_none_or(|parent| restored_worktree_belongs_to_parent(parent, &live)),
        session_path_is_usable(&live),
    )
    .ok_or(())?;

    {
        let core = before_deadline(deadline, shared.core.lock())
            .await
            .ok_or(())?;
        if core
            .sessions
            .get(&channel_key)
            .and_then(|session| session.current_path.as_deref())
            != current_path
        {
            return Err(());
        }
    }
    let row_key = row.session_key().ok_or(())?;
    if !save_cwd_with_source(
        shared,
        provider,
        channel_key,
        &ids,
        deadline,
        sqlx::query(
            "UPDATE sessions SET cwd = $1
             WHERE id = $2 AND session_key = $3 AND channel_id = $4
               AND provider = $5 AND discord_token_hash = $6
               AND hosted_execution = $7 AND cwd IS NOT DISTINCT FROM $8
               AND claude_session_id IS NOT DISTINCT FROM $9
               AND raw_provider_session_id IS NOT DISTINCT FROM $10",
        )
        .bind(&path)
        .bind(row.session_id())
        .bind(row_key)
        .bind(&channel)
        .bind(provider.as_str())
        .bind(&shared.token_hash)
        .bind(expected)
        .bind(observed_cwd)
        .bind(ids.claude_session_id.as_deref())
        .bind(ids.raw_provider_session_id.as_deref())
        .execute(pool),
    )
    .await
    {
        return Err(());
    }
    tracing::info!(
        channel_id = channel,
        "reconciled cwd against the local hosted execution"
    );
    Ok(Some(path))
}

pub async fn restore_thread_worktree_path_from_db(
    pg_pool: Option<&sqlx::PgPool>,
    token_hash: &str,
    provider: &ProviderKind,
    channel_name: &str,
    channel_id: u64,
    deadline: Option<Instant>,
) -> Option<RestoredCwd> {
    find_cwd(
        pg_pool?,
        token_hash,
        provider,
        channel_name,
        channel_id,
        deadline,
        true,
    )
    .await
}
