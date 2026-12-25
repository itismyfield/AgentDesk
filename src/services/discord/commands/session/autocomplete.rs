#[cfg(unix)]
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use poise::serenity_prelude::{ChannelId, CreateAutocompleteResponse};

use super::super::super::Context;
use super::super::autocomplete::{authorized, complete, query_deadline};
use super::resume_key::resume_key;
#[cfg(unix)]
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
#[cfg(unix)]
use crate::db::dispatched_sessions::hosted_execution::{
    HostedLookup, HostedLookupKey, HostedRecord, load_hosted_execution_pg,
};
use crate::db::dispatched_sessions::{
    load_live_bound_session_ids_pg, load_session_rebind_context_pg,
};
use crate::services::discord::SharedData;
use crate::services::provider::ProviderKind;
use crate::services::session_resume::catalog;

pub(super) async fn autocomplete_session(
    ctx: Context<'_>,
    partial: &str,
) -> CreateAutocompleteResponse {
    let deadline = query_deadline(ctx).await;
    complete(ctx, partial, async {
        if !authorized(ctx).await {
            return Vec::new();
        }
        let data = ctx.data();
        session_choices(
            &data.shared,
            &data.provider,
            ctx.channel_id(),
            partial,
            deadline,
        )
        .await
        .unwrap_or_default()
    })
    .await
}

pub(in crate::services::discord) async fn session_choices(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    partial: &str,
    deadline: Instant,
) -> Option<Vec<(String, String)>> {
    #[cfg(unix)]
    if *provider == ProviderKind::Antigravity {
        return agy_choice(shared, channel).await.map(|choice| vec![choice]);
    }
    let pool = shared.pg_pool.as_ref()?;
    let key = resume_key(shared, channel, provider).await?;
    let context = load_session_rebind_context_pg(pool, &key).await.ok()??;
    let cwd = context.cwd?;
    let live = load_live_bound_session_ids_pg(pool).await.ok()?;
    let kind = crate::services::tui_o::cutover::intake_route::provider_kind(provider.as_str())?;
    let choices = catalog::provider_choices(
        kind,
        channel.get(),
        cwd,
        context.claude_session_id,
        live,
        partial.to_owned(),
        deadline - Duration::from_millis(200),
    )
    .await;
    Some(
        choices
            .into_iter()
            .map(|choice| (choice.label, choice.session_id))
            .collect(),
    )
}

#[cfg(unix)]
async fn agy_choice(shared: &Arc<SharedData>, channel: ChannelId) -> Option<(String, String)> {
    use crate::services::tui_o::writer::agy_delivery::recorded_conversation;
    let provider = ProviderKind::Antigravity;
    let pool = shared.pg_pool.as_ref()?;
    let channel_id = channel.get().to_string();
    let key = HostedLookupKey::Canonical {
        provider: provider.as_str(),
        identity: CanonicalSessionIdentity {
            kind: SessionIdentityKind::DiscordChannel,
            discord_token_hash: &shared.token_hash,
            channel_id: &channel_id,
        },
    };
    let HostedLookup::Found(row) = load_hosted_execution_pg(pool, key).await else {
        return None;
    };
    let owner =
        crate::services::turn_host::expected_owner(&provider, channel.get(), row.session_key())?;
    let HostedRecord::Known(record) = row.record else {
        return None;
    };
    if record.owner != owner {
        return None;
    }
    let (native, cwd) = tokio::task::spawn_blocking(move || {
        recorded_conversation(&record).filter(|(_, cwd)| Path::new(cwd).is_dir())
    })
    .await
    .ok()??;
    let worktree = Path::new(&cwd).file_name()?.to_string_lossy();
    Some((format!("기록된 대화 · {worktree}"), native))
}

pub(super) async fn autocomplete_cwd(
    ctx: Context<'_>,
    partial: &str,
) -> CreateAutocompleteResponse {
    complete(ctx, partial, async {
        if !authorized(ctx).await {
            return Vec::new();
        }
        let core = ctx.data().shared.core.lock().await;
        core.sessions
            .get(&ctx.channel_id())
            .and_then(|session| session.current_path.as_ref())
            .map(|path| (format!("현재 작업 · {path}"), path.clone()))
            .into_iter()
            .collect()
    })
    .await
}
